package org.altoradb.jdbc;

import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.net.ProtocolException;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.CharacterCodingException;
import java.sql.SQLDataException;
import java.sql.SQLWarning;
import java.time.DateTimeException;
import java.time.LocalDateTime;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.regex.Pattern;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;

/** Кадры v6–v12. Все длины проверяются до выделения памяти и чтения данных. */
final class Wire {
    static final int MAX_FRAME = 1 << 20;
    static final int MAX_CALL_TEXT = 32767;
    private static final int MAX_TEXT = 4000;
    private static final BigInteger DECIMAL_LIMIT = BigInteger.TEN.pow(38);
    private static final Pattern COLUMN_NAME = Pattern.compile("[A-Z][A-Z0-9_$]{0,29}");
    private static final Pattern BIND_NAME = Pattern.compile("[A-Z][A-Z0-9_]{0,29}");
    private static final Pattern ERROR = Pattern.compile("[A-Z][A-Z0-9_\\-]{0,39}");

    private Wire() {}

    static ByteBuffer buffer(int size) {
        return ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN);
    }

    static void require(boolean valid) throws ProtocolException {
        if (!valid) throw new ProtocolException("Неверный ответ протокола");
    }

    // Возвращаем буфер в режиме записи. Номер резервируется только после проверки данных.
    static ByteBuffer request(char opcode, int payloadSize) {
        return buffer(9 + payloadSize).put((byte) opcode).putLong(0);
    }

    static ByteBuffer sql(char opcode, String sql) throws SQLDataException {
        ByteBuffer text = encode(sql, 65536);
        return request(opcode, text.remaining()).put(text);
    }

    private static ByteBuffer encode(String value, int max) throws SQLDataException {
        if (value == null || value.length() > max || value.indexOf(0) >= 0) {
            throw new SQLDataException("Недопустимая строка");
        }
        try {
            ByteBuffer bytes = UTF_8.newEncoder().encode(java.nio.CharBuffer.wrap(value));
            if (bytes.remaining() > max) throw new SQLDataException("Слишком длинная строка");
            return bytes;
        } catch (CharacterCodingException e) {
            throw new SQLDataException("Некорректный текст", "22021", e);
        }
    }

    static void checkDate(LocalDateTime date) throws SQLDataException {
        if (date.getYear() < 1 || date.getYear() > 9999 || date.getNano() != 0) {
            throw new SQLDataException("DATE требует год от 1 до 9999 и целые секунды", "22007");
        }
    }

    static void checkDecimal(BigDecimal value) throws SQLDataException {
        if (value.unscaledValue().abs().compareTo(DECIMAL_LIMIT) >= 0) {
            throw new SQLDataException("Коэффициент NUMBER превышает 38 цифр", "22003");
        }
    }

    static ByteBuffer execute(long plan, List<?> args, int expected, boolean allowDate, boolean allowDecimal)
            throws SQLDataException {
        if (args.size() != expected || expected > 32) {
            throw new SQLDataException("Неверное число привязок");
        }
        ByteBuffer body = request('E', 12 + expected * (5 + MAX_TEXT));
        body.putLong(plan).putInt(expected);
        for (int i = 0; i < expected; i++) {
            Object value = args.get(i);
            if (value == null || "".equals(value)) {
                body.put((byte) 0);
            } else if (value instanceof Long n) {
                body.put((byte) 1).putLong(n);
            } else if (value instanceof String text) {
                ByteBuffer bytes = encode(text, MAX_TEXT);
                body.put((byte) 2).putInt(bytes.remaining()).put(bytes);
            } else if (allowDecimal && value instanceof BigDecimal decimal) {
                checkDecimal(decimal);
                BigInteger coefficient = decimal.unscaledValue();
                // Младшая половина i128 идёт первой. Арифметический сдвиг сохраняет знак.
                body.put((byte) 5).putLong(coefficient.longValue())
                        .putLong(coefficient.shiftRight(64).longValue()).putInt(decimal.scale());
            } else if (allowDate && value instanceof LocalDateTime date) {
                checkDate(date);
                body.put((byte) 4).putShort((short) date.getYear())
                        .put((byte) date.getMonthValue()).put((byte) date.getDayOfMonth())
                        .put((byte) date.getHour()).put((byte) date.getMinute()).put((byte) date.getSecond());
            } else {
                throw new SQLDataException("Неподдерживаемый тип привязки");
            }
        }
        return body;
    }

    static ByteBuffer call(long plan, List<V6Session.Slot> slots, List<?> inputs) throws SQLDataException {
        int size = 12; // Номер плана и количество позиций.
        int expected = 0;
        for (var slot : slots) {
            size++; // Направление.
            if (slot.isOut()) {
                size += Integer.BYTES;
            } else {
                expected++;
                size += 1 + slot.capacity() + (slot.isText() ? Integer.BYTES : 0);
            }
        }
        if (inputs.size() != expected) throw new SQLDataException("Неверное число IN");
        var body = request('E', size).putLong(plan).putInt(slots.size());
        int index = 0;
        for (var slot : slots) {
            body.put((byte) slot.direction());
            if (slot.isOut()) {
                body.putInt(slot.capacity());
                continue;
            }
            Object value = inputs.get(index++);
            if (value == null || (slot.isText() && "".equals(value))) {
                body.put((byte) 0);
            } else if (!slot.isText() && value instanceof Long n) {
                body.put((byte) 1).putLong(n);
            } else if (slot.isText() && value instanceof String text) {
                var bytes = encode(text, slot.width());
                body.put((byte) 2).putInt(bytes.remaining()).put(bytes);
            } else {
                throw new SQLDataException("Неверный тип IN");
            }
        }
        return body;
    }

    static List<Object> outputs(ByteBuffer in, List<V6Session.Slot> slots) throws IOException {
        require(in.get() == 3 && in.getInt() == slots.stream().filter(V6Session.Slot::isOut).count());
        List<Object> values = new ArrayList<>();
        for (var slot : slots) {
            if (!slot.isOut()) continue;
            int tag = in.get();
            if (tag == 0) {
                values.add(null);
            } else {
                require(tag == (slot.isText() ? 2 : 1));
                values.add(slot.isText() ? text(in, slot.width()) : in.getLong());
            }
        }
        return Collections.unmodifiableList(values);
    }

    static void send(Socket socket, ByteBuffer body) throws IOException {
        int size = body.position();
        require(size > 0 && size <= MAX_FRAME);
        OutputStream out = socket.getOutputStream();
        out.write(buffer(4).putInt(size).array());
        out.write(body.array(), 0, size);
    }

    // Нулевой номер обозначает H, единственную команду без request_id.
    static ByteBuffer receive(Socket socket, long request) throws IOException, V6Session.ServerError {
        DataInputStream in = new DataInputStream(socket.getInputStream());
        int size = Integer.reverseBytes(in.readInt());
        require(size > 0 && size <= MAX_FRAME);
        ByteBuffer reply = buffer(size);
        in.readFully(reply.array());
        int status = reply.get();
        if (request != 0) require(reply.getLong() == request);
        if (status == 1) throw new V6Session.ServerError(errorCode(reply));
        require(status == 0);
        return reply;
    }

    private static String errorCode(ByteBuffer in) throws ProtocolException {
        require(in.remaining() >= 1 && in.remaining() <= 40);
        String code = US_ASCII.decode(in).toString();
        require(ERROR.matcher(code).matches());
        return code;
    }

    static SQLWarning packageWarning(ByteBuffer in, int expectedPart) throws ProtocolException {
        int part = in.get();
        int status = in.get();
        require(part == expectedPart);
        if (status == 0) return null;
        require(status == 1);
        long line = Integer.toUnsignedLong(in.getInt());
        long column = Integer.toUnsignedLong(in.getInt());
        // ALTER компилирует сохранённый текст. Учитываем и позицию в конце файла.
        require(line > 0 && column > 0 && (line - 1) + (column - 1) <= 65536);
        String name = part == 1 ? "SPECIFICATION" : "BODY";
        return new SQLWarning("PACKAGE " + name + " INVALID " + errorCode(in)
                + " (строка " + line + ", столбец " + column + ")", "01000");
    }

    static long id(ByteBuffer in) throws ProtocolException {
        long value = in.getLong();
        require(value != 0);
        return value;
    }

    static List<String> columnNames(ByteBuffer in) throws ProtocolException {
        return names(in, COLUMN_NAME);
    }

    static List<String> bindNames(ByteBuffer in) throws ProtocolException {
        return names(in, BIND_NAME);
    }

    private static List<String> names(ByteBuffer in, Pattern pattern) throws ProtocolException {
        int count = in.getInt();
        require(count >= 0 && count <= 32);
        List<String> names = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            int size = Byte.toUnsignedInt(in.get());
            require(size >= 1 && size <= 30 && size <= in.remaining());
            String name = US_ASCII.decode(in.slice(in.position(), size)).toString();
            require(pattern.matcher(name).matches());
            in.position(in.position() + size);
            names.add(name);
        }
        return List.copyOf(names);
    }

    static V6Session.Descriptor descriptor(ByteBuffer in, String name, int version) throws ProtocolException {
        if (version == 6) {
            int width = in.getInt();
            require(width >= 0 && width <= MAX_TEXT);
            return width == 0 ? new V6Session.Descriptor(name, 1, 0, 19, 0, 8)
                    : new V6Session.Descriptor(name, 2, 0, 0, 0, width);
        }
        int tag = Byte.toUnsignedInt(in.get());
        int nullable = Byte.toUnsignedInt(in.get());
        int precision = Byte.toUnsignedInt(in.get());
        int scale = Byte.toUnsignedInt(in.get());
        int width = in.getInt();
        require(nullable <= 2);
        require(switch (tag) {
            case 1 -> precision == 19 && scale == 0 && width == 8;
            case 2 -> precision == 0 && scale == 0 && width >= 1 && width <= MAX_TEXT;
            case 3 -> precision >= 1 && precision <= 38 && scale <= precision && width == 16;
            case 4 -> precision == 0 && scale == 0 && width == 7;
            default -> false;
        });
        return new V6Session.Descriptor(name, tag, nullable, precision, scale, width);
    }

    static List<List<Object>> rows(ByteBuffer in, List<V6Session.Descriptor> columns, int limit)
            throws IOException {
        int count = in.getInt();
        require(count >= 0 && count <= limit);
        List<List<Object>> rows = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            List<Object> row = new ArrayList<>(columns.size());
            for (var column : columns) row.add(cell(in, column));
            // List.copyOf отвергает SQL NULL.
            rows.add(Collections.unmodifiableList(row));
        }
        return List.copyOf(rows);
    }

    private static Object cell(ByteBuffer in, V6Session.Descriptor column) throws IOException {
        int tag = in.get();
        if (tag == 0) {
            require(column.nullable() != 1);
            return null;
        }
        require(tag == column.tag());
        return switch (tag) {
            case 1 -> in.getLong();
            case 2 -> text(in, column.width());
            case 3 -> decimal(in, column);
            case 4 -> date(in);
            default -> throw new ProtocolException("Неизвестный тип ячейки");
        };
    }

    private static BigDecimal decimal(ByteBuffer in, V6Session.Descriptor column) throws ProtocolException {
        // Знаковый коэффициент i128 передаётся младшим байтом вперёд.
        byte[] coefficient = new byte[16];
        for (int i = coefficient.length - 1; i >= 0; i--) coefficient[i] = in.get();
        BigDecimal value = new BigDecimal(new BigInteger(coefficient), column.scale());
        require(value.precision() <= column.precision());
        return value;
    }

    private static LocalDateTime date(ByteBuffer in) throws ProtocolException {
        int year = Short.toUnsignedInt(in.getShort());
        require(year >= 1 && year <= 9999);
        try {
            return LocalDateTime.of(year, in.get(), in.get(), in.get(), in.get(), in.get());
        } catch (DateTimeException e) {
            throw new ProtocolException("Некорректная дата в ответе");
        }
    }

    private static String text(ByteBuffer in, int width) throws IOException {
        int size = in.getInt();
        require(size > 0 && size <= width && size <= in.remaining());
        String value = UTF_8.newDecoder().decode(in.slice(in.position(), size)).toString();
        require(value.indexOf(0) < 0);
        in.position(in.position() + size);
        return value;
    }
}
