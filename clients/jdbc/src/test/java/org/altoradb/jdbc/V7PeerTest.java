package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.channels.ServerSocketChannel;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSetMetaData;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Arrays;
import java.util.List;
import java.util.Properties;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.PeerTest.*;

/** Эталонные ответы P и F строим без кодеков драйвера. */
final class V7PeerTest {
    private static final String QUERY = "select * from app.t";
    private static final int MIB = 1 << 20;

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Нарушение контракта JDBC v7");
    }

    static Connection connect(int port, int version) throws SQLException {
        return connect(port, version, null);
    }

    static Connection connect(int port, int version, Integer extensions) throws SQLException {
        var options = new Properties();
        options.setProperty("protocolVersion", Integer.toString(version));
        if (extensions != null) options.setProperty("protocolExtensions", extensions.toString());
        return DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
    }

    private static ByteBuffer hello() {
        return buffer().put((byte) 0).put((byte) 7).putInt(63).putLong(9)
                .putShort((short) 65535).put(new byte[16]);
    }

    private static void properties() throws Exception {
        try (var listener = ServerSocketChannel.open()) {
            listener.bind(new InetSocketAddress("127.0.0.1", 0)).configureBlocking(false);
            String url = "jdbc:altoradb://127.0.0.1:" + listener.socket().getLocalPort();
            var driver = new AltoraDriver();
            var info = driver.getPropertyInfo(url, null);
            check(info.length == 1 && "protocolVersion".equals(info[0].name));
            check(!info[0].required && "6".equals(info[0].value));
            check(Arrays.equals(info[0].choices, new String[]{"6", "7", "8", "9", "10", "11", "12"}));
            var options = new Properties();
            options.setProperty("protocolVersion", "7");
            check("7".equals(driver.getPropertyInfo(url, options)[0].value));
            // Ограничиваем ожидание и при регрессии, когда драйвер всё же пытается читать H.
            var attempts = new FutureTask<Void>(() -> {
                for (Object value : List.of("", "5", "13", "012", "12 ", 12, "011", "11 ", 11, "010", "10 ", 10, "09", "9 ", 9, "07", "7 ", 7, "08", "8 ", 8, "7")) {
                    options.put("protocolVersion", value);
                    if (value.equals("7")) options.setProperty("unknown", "x");
                    invalidProperties(driver, url, listener, options);
                }
                options.clear();
                options.setProperty("protocolExtensions", "0");
                invalidProperties(driver, url, listener, options);
                for (int version : List.of(6, 7, 8, 9, 10, 12)) {
                    options.setProperty("protocolVersion", Integer.toString(version));
                    invalidProperties(driver, url, listener, options);
                }
                options.setProperty("protocolVersion", "11");
                for (Object value : List.of("", "1", "0512", "512 ", " 1024", "+1024", "0x400", "-1", "2048", 512)) {
                    options.put("protocolExtensions", value);
                    invalidProperties(driver, url, listener, options);
                }
                return null;
            });
            new Thread(attempts).start();
            attempts.get(5, TimeUnit.SECONDS);
        }
    }

    private static void invalidProperties(AltoraDriver driver, String url, ServerSocketChannel listener,
                                          Properties options) throws Exception {
        for (var invalid : List.of(options, new Properties(options))) {
            try {
                driver.connect(url, invalid);
                throw new AssertionError("Приняты неверные настройки JDBC");
            } catch (SQLFeatureNotSupportedException expected) {
                try (var unexpected = listener.accept()) {
                    check(unexpected == null);
                }
            }
        }
    }

    private static void negotiation() throws Exception {
        test(6, socket -> {
            send(socket, hello().put(1, (byte) 6).putInt(2, 31));
            read(socket, 'C', 1);
            send(socket, ok(1));
        }, port -> {
            try (var connection = connect(port, 6)) {
                check(!connection.isClosed());
            }
        });
        for (var bad : List.of(hello().put(1, (byte) 6), hello().putInt(2, 31), hello().putInt(2, 127),
                hello().putLong(6, 0), hello().putShort(14, (short) 0), hello().position(31),
                hello().put((byte) 0), buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(7, bad);
        }
    }

    static void reject(int version, ByteBuffer bad) throws Exception {
        reject(version, null, bad);
    }

    static void reject(int version, Integer extensions, ByteBuffer bad) throws Exception {
        test(version, extensions, socket -> {
            send(socket, bad);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var connection = connect(port, version, extensions)) {
                throw new AssertionError("Принят неверный ответ H, closed=" + connection.isClosed());
            } catch (SQLNonTransientConnectionException e) {
                check(bad.get(0) == 0 && "08001".equals(e.getSQLState()));
            } catch (V6Session.ServerError e) {
                check(bad.get(0) == 1 && "BAD_VERSION".equals(e.code()));
            }
        });
    }

    static byte[] descriptor(int tag, int nulls, int p, int s, int size) {
        return ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN)
                .put((byte) tag).put((byte) nulls).put((byte) p).put((byte) s).putInt(size).array();
    }

    static ByteBuffer plan(String... names) {
        var frame = ByteBuffer.allocate(2048).order(ByteOrder.LITTLE_ENDIAN);
        frame.put(ok(1).flip()).putLong(1).put((byte) 1).putInt(names.length);
        for (String name : names) frame.put((byte) name.length()).put(name.getBytes(US_ASCII));
        return frame;
    }

    private static void badPlan(ByteBuffer bad) throws Exception {
        test(7, socket -> {
            send(socket, hello());
            read(socket, 'P', 1);
            send(socket, bad);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var connection = connect(port, 7)) {
                try (var st = connection.prepareStatement(QUERY)) {
                    throw new AssertionError("Принят неверный ответ P, closed=" + st.isClosed());
                } catch (SQLNonTransientConnectionException e) {
                    check("08006".equals(e.getSQLState()) && connection.isClosed());
                }
            }
        });
    }

    private static void plans() throws Exception {
        for (byte[] desc : List.of(
                descriptor(0, 0, 0, 0, 0), descriptor(5, 1, 0, 0, 7),
                descriptor(1, 0, 18, 0, 8), descriptor(1, 0, 19, 1, 8), descriptor(1, 0, 19, 0, 0),
                descriptor(2, 0, 0, 0, 0), descriptor(2, 0, 0, 0, 4001), descriptor(2, 0, 1, 0, 1),
                descriptor(3, 3, 5, 2, 16), descriptor(3, 0, 0, 0, 16), descriptor(3, 0, 39, 0, 16),
                descriptor(3, 0, 5, 6, 16), descriptor(3, 0, 5, 255, 16), descriptor(3, 1, 5, 2, 15),
                descriptor(4, 0, 0, 0, 8), descriptor(4, 0, 0, 1, 7), descriptor(4, 0, 19, 0, 7))) {
            badPlan(plan("A").putInt(0).put(desc));
        }
        var date = descriptor(4, 0, 0, 0, 7);
        badPlan(plan("A").putInt(2).put(new byte[]{1, 'P', 1, 'P'}).put(date));
        badPlan(plan("A").putInt(1).put(new byte[]{2, 'P', '$'}).put(date));
        badPlan(plan("A").putInt(0).putInt(0)); // Ширина v6 вместо дескриптора.
        badPlan(plan("A").putInt(0).put(date).put((byte) 0));
    }

    private static void execute(Socket socket, ByteBuffer plan) throws Exception {
        send(socket, hello());
        read(socket, 'P', 1);
        send(socket, plan);
        var e = read(socket, 'E', 2);
        check(e.getLong() == 1 && e.getInt() == 0 && !e.hasRemaining());
        send(socket, ok(2).put((byte) 1).putLong(7));
    }

    private static void fetch(Socket socket, long request, int limit, ByteBuffer result) throws Exception {
        var f = read(socket, 'F', request);
        check(f.getLong() == 7 && f.getInt() == limit && !f.hasRemaining());
        send(socket, result);
    }

    static void close(Socket socket, long request) throws Exception {
        check(read(socket, 'X', request).getLong() == 7);
        send(socket, ok(request++));
        check(read(socket, 'R', request).getLong() == 1);
        send(socket, ok(request++));
        read(socket, 'C', request);
        send(socket, ok(request));
    }

    private static ByteBuffer decimal(ByteBuffer out, long coefficient) {
        return out.put((byte) 3).putLong(coefficient).putLong(coefficient >> 63);
    }

    private static ByteBuffer date(ByteBuffer out, int year, int second) {
        return out.put((byte) 4).putShort((short) year).put(new byte[]{2, 29, 23, 59, (byte) second});
    }

    private static void metadata(ResultSetMetaData m) throws SQLException {
        check(m.getColumnCount() == 4);
        check(m.getColumnName(1).equals("N") && m.getColumnLabel(4).equals("N"));
        check(m.getColumnType(1) == Types.NUMERIC && m.getColumnTypeName(1).equals("NUMBER"));
        check(m.getColumnClassName(1).equals(BigDecimal.class.getName()) && m.isSigned(1));
        check(m.getPrecision(1) == 5 && m.getScale(1) == 2 && m.getColumnDisplaySize(1) == 7);
        check(m.isNullable(1) == ResultSetMetaData.columnNullable);
        check(m.getColumnType(2) == Types.TIMESTAMP && m.getColumnTypeName(2).equals("DATE"));
        check(m.getColumnClassName(2).equals(LocalDateTime.class.getName()) && !m.isSigned(2));
        check(m.getPrecision(2) == 19 && m.getScale(2) == 0 && m.getColumnDisplaySize(2) == 19);
        check(m.getColumnType(3) == Types.VARCHAR && m.getPrecision(3) == 4);
        check(m.isNullable(3) == ResultSetMetaData.columnNullableUnknown);
        check(m.getColumnType(4) == Types.NUMERIC && m.getPrecision(4) == 19 && m.getScale(4) == 0);
        check(m.isNullable(4) == ResultSetMetaData.columnNoNulls);
    }

    private static void values() throws Exception {
        test(7, socket -> {
            execute(socket, plan("N", "D", "T$", "N").putInt(0)
                    .put(descriptor(3, 2, 5, 2, 16)).put(descriptor(4, 2, 0, 0, 7))
                    .put(descriptor(2, 0, 0, 0, 4)).put(descriptor(1, 1, 19, 0, 8)));
            var rows = ok(3).putInt(2).put(new byte[]{0, 0, 0, 1}).putLong(42);
            decimal(rows, -1231);
            date(rows, 2024, 59);
            rows.put((byte) 2).putInt(4).put("ёж".getBytes(UTF_8)).put((byte) 1).putLong(-1);
            fetch(socket, 3, 64, rows);
            close(socket, 4);
        }, port -> {
            try (var c = connect(port, 7); var st = c.prepareStatement(QUERY)) {
                metadata(st.getMetaData());
                try (var rs = st.executeQuery()) {
                    metadata(rs.getMetaData());
                    check(rs.next() && rs.findColumn("n") == 1);
                    check(rs.getObject(1) == null && rs.wasNull());
                    check(rs.getBigDecimal("N") == null && rs.wasNull());
                    check(rs.getInt(1) == 0 && rs.wasNull());
                    check(rs.getString(2) == null && rs.wasNull());
                    check(rs.getObject("D", LocalDateTime.class) == null && rs.wasNull());
                    check(rs.getString("T$") == null && rs.wasNull());
                    check(rs.getLong(4) == 42 && !rs.wasNull());
                    metadata(rs.getMetaData());
                    check(rs.next());
                    try {
                        rs.getLong(1);
                        throw new AssertionError("Незаметная потеря дробной части");
                    } catch (SQLDataException e) {
                        check("22003".equals(e.getSQLState()) && !c.isClosed());
                    }
                    var amount = new BigDecimal("-12.31");
                    var time = LocalDateTime.of(2024, 2, 29, 23, 59, 59);
                    check(amount.equals(rs.getObject("N")) && !rs.wasNull());
                    check(amount.equals(rs.getBigDecimal(1)) && !rs.wasNull());
                    check("-12.31".equals(rs.getString(1)) && !rs.wasNull());
                    check(time.equals(rs.getObject(2)) && !rs.wasNull());
                    check(time.equals(rs.getObject("D", LocalDateTime.class)) && !rs.wasNull());
                    check("2024-02-29 23:59:59".equals(rs.getString(2)) && !rs.wasNull());
                    check("ёж".equals(rs.getString(3)) && !rs.wasNull());
                    check(BigDecimal.valueOf(-1).equals(rs.getObject(4)) && !rs.wasNull());
                }
            }
        });
    }

    // Первая строка корректна. Ошибка в конце порции обязана прервать уже первый next().
    private static void badFetch(byte[] desc, ByteBuffer bad) throws Exception {
        test(7, socket -> {
            execute(socket, plan("X").putInt(0).put(desc));
            fetch(socket, 3, 2, bad);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var c = connect(port, 7); var st = c.prepareStatement(QUERY)) {
                st.setFetchSize(2);
                try (var rs = st.executeQuery()) {
                    try {
                        rs.next();
                        throw new AssertionError("Принята часть неверной порции");
                    } catch (SQLNonTransientConnectionException e) {
                        check("08006".equals(e.getSQLState()) && rs.isClosed() && c.isClosed());
                    }
                }
            }
        });
    }

    private static void malformedRows() throws Exception {
        var date = descriptor(4, 2, 0, 0, 7);
        for (int year : new int[]{0, 1900, 10000}) {
            badFetch(date, date(date(ok(3).putInt(2), 2000, 0), year, 0));
        }
        badFetch(date, date(date(ok(3).putInt(2), 2000, 0), 2000, 60));
        badFetch(date, date(ok(3).putInt(2), 2000, 0).put((byte) 1).putLong(42));
        badFetch(date, date(ok(3).putInt(2), 2000, 0).put((byte) 4).putShort((short) 2024));
        badFetch(date, ok(3).putInt(2).put(new byte[]{0, 0, 0}));
        badFetch(date, ok(3).putInt(3).put(new byte[]{0, 0, 0}));
        badFetch(descriptor(4, 1, 0, 0, 7), date(ok(3).putInt(2), 2000, 0).put((byte) 0));
        badFetch(descriptor(3, 1, 38, 0, 16),
                decimal(ok(3).putInt(2), 1).put((byte) 3).putLong(0).putLong(Long.MIN_VALUE));
        for (long coefficient : new long[]{-100000, 100000}) {
            badFetch(descriptor(3, 1, 5, 2, 16), decimal(decimal(ok(3).putInt(2), 1), coefficient));
        }
        badFetch(descriptor(2, 0, 0, 0, 4),
                ok(3).putInt(2).put((byte) 0).put((byte) 2).putInt(1).put((byte) 0xd0));
    }

    private static ByteBuffer widePlan() {
        String[] names = new String[32];
        Arrays.fill(names, "X");
        return plan(names).putInt(0);
    }

    private static void limit(byte[] desc, int fetchSize, int expected) throws Exception {
        test(7, socket -> {
            var plan = widePlan();
            for (int i = 0; i < 32; i++) plan.put(desc);
            execute(socket, plan);
            fetch(socket, 3, expected, ok(3).putInt(0));
            close(socket, 4);
        }, port -> {
            try (var c = connect(port, 7); var st = c.prepareStatement(QUERY)) {
                st.setFetchSize(fetchSize);
                try (var rs = st.executeQuery()) {
                    check(!rs.next());
                }
            }
        });
    }

    private static ByteBuffer page(int request, int width, int count, int start) {
        var frame = ByteBuffer.allocate(MIB).order(ByteOrder.LITTLE_ENDIAN);
        frame.put(ok(request).flip()).putInt(count);
        byte[] full = "x".repeat(4000).getBytes(US_ASCII);
        for (int i = 0; i < count; i++) {
            for (int col = 0; col < 29; col++) frame.put((byte) 2).putInt(4000).put(full);
            decimal(frame, start + i);
            date(frame, 2000, 0);
            frame.put((byte) 2).putInt(width).put(full, 0, width);
        }
        return frame;
    }

    private static void boundary(int width, int limit) throws Exception {
        test(7, socket -> {
            var plan = widePlan();
            for (int col = 0; col < 29; col++) plan.put(descriptor(2, 0, 0, 0, 4000));
            execute(socket, plan.put(descriptor(3, 1, 38, 0, 16))
                    .put(descriptor(4, 1, 0, 0, 7)).put(descriptor(2, 1, 0, 0, width)));
            var first = page(3, width, limit, 1);
            check(first.position() == (width == 332 ? MIB : 932077));
            fetch(socket, 3, limit, first);
            fetch(socket, 4, limit, page(4, width, 10 - limit, limit + 1));
            fetch(socket, 5, limit, ok(5).putInt(0));
            close(socket, 6);
        }, port -> {
            try (var c = connect(port, 7); var st = c.prepareStatement(QUERY); var rs = st.executeQuery()) {
                rs.setFetchSize(1024);
                for (int row = 1; row <= 10; row++) {
                    check(rs.next() && rs.getRow() == row && rs.getInt(30) == row);
                    check(rs.getString(1).length() == 4000 && rs.getString(32).length() == width);
                    check("2000-02-29 23:59:00".equals(rs.getString(31)));
                }
                check(!rs.next() && !rs.next());
            }
        });
    }

    static void run() throws Exception {
        properties();
        negotiation();
        plans();
        values();
        malformedRows();
        limit(descriptor(2, 0, 0, 0, 4000), 1024, 8);
        limit(descriptor(2, 0, 0, 0, 4000), 0, 8);
        limit(descriptor(2, 0, 0, 0, 4000), 3, 3);
        limit(descriptor(3, 0, 38, 0, 16), 1024, 1024);
        boundary(332, 9);
        boundary(333, 8);
        System.out.println("OK проверка описаний, значений и порций JDBC v7");
    }
}
