package org.altoradb.jdbc;

import java.io.IOException;
import java.math.BigInteger;
import java.net.InetSocketAddress;
import java.net.Proxy;
import java.net.Socket;
import java.nio.BufferUnderflowException;
import java.nio.ByteBuffer;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.SQLWarning;
import java.sql.Types;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;

import static org.altoradb.jdbc.Wire.require;

/** Одна локальная сессия v6–v12. Только cancel обходит очередь основного канала. */
public final class V6Session implements AutoCloseable {
    private static final int DATE_FILTER = 0x200;
    private static final int NUMBER_FILTER = 0x400;

    public enum Kind { SELECT, INSERT, UPDATE, DELETE, OUTPUT }
    public record Column(String name, int width) {}

    // width — максимальный размер данных без тега ячейки и префикса длины текста.
    record Descriptor(String name, int tag, int nullable, int precision, int scale, int width) {
        int maxBytes() { return width + (tag == 2 ? 5 : 1); }
    }

    public sealed interface Result permits Cursor, Count {}
    public record Count(BigInteger rows) implements Result {}

    public static final class ServerError extends SQLException {
        private static final long serialVersionUID = 1L;

        ServerError(String code) {
            super(code);
        }

        public String code() { return getMessage(); }
    }

    // В описании P нулевая ширина означает NUMBER, в E его ёмкость равна восьми байтам.
    record Slot(int direction, int width) {
        boolean isOut() { return direction == 2; }
        boolean isText() { return width != 0; }
        int capacity() { return isText() ? width : Long.BYTES; }
        int jdbcType() { return isText() ? Types.VARCHAR : Types.NUMERIC; }
    }

    public final class Plan {
        private final long id;
        private final Kind kind;
        private final List<Descriptor> descriptors;
        private final List<String> parameters;
        private final List<Slot> slots;

        private Plan(ByteBuffer in) throws IOException {
            id = Wire.id(in);
            int tag = in.get();
            require(tag >= 1 && tag <= 5);
            kind = Kind.values()[tag - 1];
            List<String> names = Wire.columnNames(in);
            require((kind == Kind.SELECT) == !names.isEmpty());
            parameters = Wire.bindNames(in);
            require(new HashSet<>(parameters).size() == parameters.size());
            List<Descriptor> description = new ArrayList<>();
            for (String name : names) description.add(Wire.descriptor(in, name, version));
            descriptors = List.copyOf(description);
            if (kind == Kind.OUTPUT) {
                List<Slot> binds = new ArrayList<>(parameters.size());
                for (int i = 0; i < parameters.size(); i++) {
                    int direction = in.get();
                    int width = in.getInt();
                    require(direction >= 1 && direction <= 3 && (width == 0 || width == Wire.MAX_CALL_TEXT));
                    binds.add(new Slot(direction, width));
                }
                slots = List.copyOf(binds);
            } else {
                slots = List.of();
            }
        }

        public Kind kind() { return kind; }
        boolean acceptsDate() {
            return switch (kind) {
                case INSERT, UPDATE -> version >= 9;
                case SELECT, DELETE -> (extensions & DATE_FILTER) != 0;
                case OUTPUT -> false;
            };
        }

        boolean acceptsDecimal() { return version >= 10 && kind != Kind.OUTPUT; }

        // Совместимость с открытым API v6, где 0 означает целое число.
        public List<Column> columns() {
            return descriptors.stream()
                    .map(d -> new Column(d.name(), d.tag() == 2 ? d.width() : 0)).toList();
        }

        List<Descriptor> descriptors() { return descriptors; }
        List<Slot> slots() { return slots; }

        private boolean acceptsCall(int count, boolean function) {
            if (kind != Kind.OUTPUT || count < 2 || count > 6 || slots.size() != count) return false;
            int outputs = 0;
            for (int i = 0; i < count; i++) {
                Slot slot = slots.get(i);
                if (!parameters.get(i).equals("P" + (i + 1)) || slot.direction() == 3) return false;
                if (slot.isOut()) outputs++;
            }
            // Порядок определяет форма исходного вызова, до получения P.
            if (function) return slots.equals(List.of(new Slot(2, 0), new Slot(1, 0)));
            if (count == 2) return slots.equals(List.of(new Slot(1, 0), new Slot(2, 0)));
            return outputs > 0 && outputs < count;
        }

        int maxBatch() {
            // В ответе F перед строками идут статус, request_id и число строк.
            int rowSize = descriptors.stream().mapToInt(Descriptor::maxBytes).sum();
            return rowSize == 0 ? 0 : Math.min(1024, (Wire.MAX_FRAME - 13) / rowSize);
        }

        public List<String> parameters() { return parameters; }

        private void checkOwner(V6Session owner) throws SQLException {
            if (owner != V6Session.this) throw new SQLException("Чужой план");
        }
    }

    public static final class Cursor implements Result {
        private final long id;
        private final Plan plan;

        private Cursor(long id, Plan plan) {
            this.id = id;
            this.plan = plan;
        }
    }

    private record Running(Plan plan, long request) {}

    private final Socket socket = new Socket(Proxy.NO_PROXY);
    private final int timeoutMillis;
    private final int version;
    private final int extensions;
    private final byte[] secret = new byte[16];
    private final long sessionId;
    private final int controlPort;
    private long lastRequest;
    private final Object cancelLock = new Object();
    private Running running;

    public V6Session(int port, int timeoutMillis) throws SQLException {
        this(port, timeoutMillis, 6);
    }

    static int defaultExtensions(int version) {
        return version == 11 ? DATE_FILTER : 0;
    }

    V6Session(int port, int timeoutMillis, int version) throws SQLException {
        this(port, timeoutMillis, version, defaultExtensions(version));
    }

    V6Session(int port, int timeoutMillis, int version, int extensions) throws SQLException {
        int allowed = version == 11 ? DATE_FILTER | NUMBER_FILTER : 0;
        if ((extensions & ~allowed) != 0) throw new SQLDataException("Недопустимые расширения протокола");
        this.extensions = version == 12 ? DATE_FILTER | NUMBER_FILTER : extensions;
        int mask = switch (version) {
            case 6 -> 31;
            case 7 -> 63;
            case 8 -> 127;
            case 9 -> 255;
            case 10 -> 511;
            case 11 -> 511 | extensions;
            case 12 -> 4095;
            default -> throw new SQLDataException("Недопустимая версия протокола");
        };
        this.version = version;
        if (port < 1 || port > 65535 || timeoutMillis < 1) {
            throw new SQLDataException("Недопустимый порт или тайм-аут");
        }
        this.timeoutMillis = timeoutMillis;
        try {
            connect(socket, port);
            var request = Wire.buffer(version == 11 ? 6 : 2).put((byte) 'H').put((byte) version);
            if (version == 11) request.putInt(extensions);
            Wire.send(socket, request);
            ByteBuffer hello = Wire.receive(socket, 0);
            try {
                require(hello.limit() == 32 && hello.get() == version && hello.getInt() == mask);
                sessionId = Wire.id(hello);
                controlPort = Short.toUnsignedInt(hello.getShort());
                require(controlPort != 0);
                hello.get(secret);
            } finally {
                Arrays.fill(hello.array(), (byte) 0);
            }
        } catch (ServerError e) {
            disconnect();
            throw e;
        } catch (IOException | BufferUnderflowException e) {
            disconnect();
            throw new SQLNonTransientConnectionException("Ошибка согласования v" + version, "08001", e);
        }
    }

    private void connect(Socket channel, int port) throws IOException {
        channel.connect(new InetSocketAddress("127.0.0.1", port), timeoutMillis);
        channel.setSoTimeout(timeoutMillis);
        channel.setTcpNoDelay(true);
    }

    boolean typedTables() { return version >= 8; }
    boolean packages() { return version == 12; }
    public long sessionId() { return sessionId; }
    public boolean isClosed() { return socket.isClosed(); }

    public synchronized Plan prepare(String sql) throws SQLException {
        Plan plan = exchange(Wire.sql('P', sql), null, Plan::new);
        if (plan.kind == Kind.OUTPUT) {
            release(plan);
            throw new SQLFeatureNotSupportedException("Блоки DBMS_OUTPUT не поддерживаются");
        }
        return plan;
    }

    Plan prepareCall(String sql, int count) throws SQLException {
        return prepareCall(sql, count, false);
    }

    synchronized Plan prepareCall(String sql, int count, boolean function) throws SQLException {
        if (!packages()) throw new SQLFeatureNotSupportedException("Вызов пакета требует v12");
        Plan plan = exchange(Wire.sql('P', sql), null, Plan::new);
        if (!plan.acceptsCall(count, function)) {
            release(plan);
            throw JdbcHandle.unsupported("Неподдерживаемая сигнатура вызова");
        }
        return plan;
    }

    // Входной список содержит только IN, результат — только OUT, оба в порядке плана.
    synchronized List<Object> executeCall(Plan plan, List<?> inputs) throws SQLException {
        plan.checkOwner(this);
        if (plan.kind != Kind.OUTPUT) throw new SQLDataException("Ожидался план вызова");
        return exchange(Wire.call(plan.id, plan.slots, inputs), plan, in -> Wire.outputs(in, plan.slots));
    }

    /** Привязки передаются в порядке Plan.parameters() как Long, String, null, LocalDateTime (запись с v9, фильтр с 0x200) или BigDecimal (с v10). */
    public synchronized Result execute(Plan plan, List<?> args) throws SQLException {
        plan.checkOwner(this);
        var body = Wire.execute(plan.id, args, plan.parameters.size(), plan.acceptsDate(), plan.acceptsDecimal());
        return exchange(body, plan, in -> {
            int tag = in.get();
            if (plan.kind == Kind.SELECT) {
                require(tag == 1);
                return new Cursor(Wire.id(in), plan);
            }
            require(tag == 2);
            return new Count(new BigInteger(Long.toUnsignedString(in.getLong())));
        });
    }

    public synchronized List<List<Object>> fetch(Cursor cursor, int limit) throws SQLException {
        cursor.plan.checkOwner(this);
        if (limit < 1 || limit > 1024) throw new SQLDataException("Недопустимый размер порции");
        return exchange(Wire.request('F', 12).putLong(cursor.id).putInt(limit), null,
                in -> Wire.rows(in, cursor.plan.descriptors, limit));
    }

    public synchronized void closeCursor(Cursor cursor) throws SQLException {
        cursor.plan.checkOwner(this);
        command(Wire.request('X', 8).putLong(cursor.id));
    }

    public synchronized void release(Plan plan) throws SQLException {
        plan.checkOwner(this);
        command(Wire.request('R', 8).putLong(plan.id));
    }

    public synchronized void ddl(String sql) throws SQLException {
        command(Wire.sql('D', sql));
    }

    synchronized SQLWarning packageDdl(JdbcSql sql) throws SQLException {
        if (!packages()) throw new SQLFeatureNotSupportedException("DDL пакетов требует v12");
        int part = sql.packagePart();
        return exchange(Wire.sql('G', sql.text()), null, in -> Wire.packageWarning(in, part));
    }

    public synchronized void transaction(String sql) throws SQLException {
        command(Wire.sql('T', sql));
    }

    private void command(ByteBuffer body) throws SQLException {
        exchange(body, null, in -> null);
    }

    @FunctionalInterface
    private interface Decoder<T> {
        T read(ByteBuffer reply) throws IOException;
    }

    // Вызывается только под монитором сессии. При потере ответа запрос не повторяем.
    private <T> T exchange(ByteBuffer body, Plan executing, Decoder<T> decoder) throws SQLException {
        if (isClosed()) throw new SQLNonTransientConnectionException("Сессия закрыта", "08003");
        if (lastRequest == -1L) {
            disconnect();
            throw new SQLNonTransientConnectionException("Номера запросов исчерпаны", "08006");
        }
        long request = ++lastRequest;
        body.putLong(1, request);
        try {
            if (executing == null) {
                Wire.send(socket, body);
            } else {
                // После отправки E отмена должна видеть номер запроса.
                // Освобождаем монитор до ожидания ответа на основном канале.
                synchronized (cancelLock) {
                    Wire.send(socket, body);
                    running = new Running(executing, request);
                }
            }
            ByteBuffer reply = Wire.receive(socket, request);
            T result = decoder.read(reply);
            require(!reply.hasRemaining());
            if (body.get(0) == 'C') require(socket.getInputStream().read() == -1);
            return result;
        } catch (IOException | BufferUnderflowException e) {
            disconnect();
            throw new SQLNonTransientConnectionException("Ошибка обмена v" + version
                    + ", результат неизвестен", "08006", e);
        } finally {
            if (executing != null) {
                synchronized (cancelLock) {
                    running = null;
                }
            }
        }
    }

    /** true означает доставку K. Окончательный результат остаётся за execute. */
    public boolean cancel(Plan plan) throws SQLException {
        plan.checkOwner(this);
        Running target;
        ByteBuffer body;
        synchronized (cancelLock) {
            target = running;
            if (target == null || target.plan != plan) return false;
            body = Wire.buffer(33).put((byte) 'K').putLong(target.request).putLong(sessionId).put(secret);
        }
        try (Socket control = new Socket(Proxy.NO_PROXY)) {
            connect(control, controlPort);
            Wire.send(control, body);
            require(!Wire.receive(control, target.request).hasRemaining());
            return true;
        } catch (ServerError e) {
            if (e.code().equals("NO_REQUEST")) return false;
            throw e;
        } catch (IOException | BufferUnderflowException e) {
            throw new SQLNonTransientConnectionException("Ошибка канала отмены", "08006", e);
        } finally {
            Arrays.fill(body.array(), (byte) 0);
        }
    }

    private void disconnect() {
        synchronized (cancelLock) {
            running = null;
            Arrays.fill(secret, (byte) 0);
        }
        try {
            socket.close();
        } catch (IOException ignored) {
            // Канал уже непригоден. Сохраняем исходную ошибку обмена.
        }
    }

    @Override
    public synchronized void close() throws SQLException {
        if (isClosed()) return;
        try {
            command(Wire.request('C', 0));
        } finally {
            disconnect();
        }
    }
}
