package org.altoradb.jdbc;

import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.ProtocolException;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.CharacterCodingException;
import java.sql.SQLDataException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.regex.Pattern;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;

/** Кадры v6. Все длины проверяются до выделения памяти и чтения данных. */
final class Wire {
    private static final int MAX_FRAME = 1 << 20;
    private static final int MAX_TEXT = 4000;
    private static final Pattern COLUMN_NAME = Pattern.compile("[A-Z][A-Z0-9_$]{0,29}");
    private static final Pattern BIND_NAME = Pattern.compile("[A-Z][A-Z0-9_]{0,29}");
    private static final Pattern ERROR = Pattern.compile("[A-Z][A-Z0-9_\\-]{0,39}");

    private Wire() {}

    static ByteBuffer buffer(int size) {
        return ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN);
    }

    static void require(boolean valid) throws ProtocolException {
        if (!valid) throw new ProtocolException("Неверный ответ протокола v6");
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

    static ByteBuffer execute(long plan, List<?> args, int expected) throws SQLDataException {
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
            } else {
                throw new SQLDataException("Неподдерживаемый тип привязки");
            }
        }
        return body;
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
        if (status == 1) {
            require(reply.remaining() >= 1 && reply.remaining() <= 40);
            String code = US_ASCII.decode(reply).toString();
            require(ERROR.matcher(code).matches());
            throw new V6Session.ServerError(code);
        }
        require(status == 0);
        return reply;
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

    static List<List<Object>> rows(ByteBuffer in, List<V6Session.Column> columns, int limit)
            throws IOException {
        int count = in.getInt();
        require(count >= 0 && count <= limit);
        List<List<Object>> rows = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            List<Object> row = new ArrayList<>(columns.size());
            for (var column : columns) row.add(cell(in, column.width()));
            // List.copyOf отвергает SQL NULL.
            rows.add(Collections.unmodifiableList(row));
        }
        return List.copyOf(rows);
    }

    private static Object cell(ByteBuffer in, int width) throws IOException {
        int tag = in.get();
        if (tag == 0) return null;
        if (tag == 1) {
            require(width == 0);
            return in.getLong();
        }
        require(tag == 2);
        int size = in.getInt();
        require(size > 0 && size <= width && size <= in.remaining());
        String value = UTF_8.newDecoder().decode(in.slice(in.position(), size)).toString();
        require(value.indexOf(0) < 0);
        in.position(in.position() + size);
        return value;
    }
}
