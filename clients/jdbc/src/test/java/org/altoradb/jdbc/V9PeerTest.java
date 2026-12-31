package org.altoradb.jdbc;

import java.net.Socket;
import java.nio.ByteBuffer;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.time.ZoneOffset;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.*;

/** Проверяем состав E и номера запросов после локальных отказов. */
final class V9PeerTest {
    private static final LocalDateTime DATE = LocalDateTime.of(2024, 2, 29, 23, 58, 57);
    private static final String INSERT = "insert into app.t values (?)";
    private static final List<LocalDateTime> INVALID = List.of(
            DATE.withYear(0), DATE.withYear(-1), DATE.withYear(10000), DATE.withNano(1));

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v9");
    }

    @FunctionalInterface
    interface Action { void run() throws SQLException; }

    static void unsupported(Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Принята неподдерживаемая привязка");
        } catch (SQLFeatureNotSupportedException expected) {
            check("0A000".equals(expected.getSQLState()));
        }
    }

    private static void invalid(Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Принята дата вне диапазона или с долями секунды");
        } catch (SQLDataException expected) {
            check("22007".equals(expected.getSQLState()));
        }
    }

    private static ByteBuffer hello(int version, int mask) {
        return buffer().put((byte) 0).put((byte) version).putInt(mask).putLong(9)
                .putShort((short) 65535).put(new byte[16]);
    }

    private static void prepare(Socket socket, int version, int mask) throws Exception {
        send(socket, hello(version, mask));
        read(socket, 'P', 1);
        send(socket, ok(1).putLong(1).put((byte) 2).putInt(0).putInt(1).put(new byte[]{2, 'P', '1'}));
    }

    private static void execute(Socket socket, int request, boolean date) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 1);
        if (date) {
            check(e.get() == 4 && e.getShort() == 2024 && e.get() == 2 && e.get() == 29);
            check(e.get() == 23 && e.get() == 58 && e.get() == 57);
        } else {
            check(e.get() == 0);
        }
        check(!e.hasRemaining());
        send(socket, ok(request).put((byte) 2).putLong(1));
    }

    private static void finish(Socket socket, int request) throws Exception {
        check(read(socket, 'R', request).getLong() == 1);
        send(socket, ok(request++));
        read(socket, 'C', request);
        send(socket, ok(request));
    }

    private static void bindings() throws Exception {
        test(9, socket -> {
            prepare(socket, 9, 255);
            execute(socket, 2, true);
            execute(socket, 3, false);
            execute(socket, 4, true);
            execute(socket, 5, false);
            finish(socket, 6);
        }, port -> {
            try (var c = connect(port, 9); var s = c.prepareStatement(INSERT)) {
                c.setAutoCommit(false);
                s.setObject(1, DATE);
                for (var bad : INVALID) {
                    invalid(() -> s.setObject(1, bad));
                    invalid(() -> s.setObject(1, bad, Types.TIMESTAMP));
                }
                unsupported(() -> s.setObject(1, DATE, Types.DATE));
                unsupported(() -> s.setObject(1, DATE, Types.TIMESTAMP_WITH_TIMEZONE));
                unsupported(() -> s.setObject(1, DATE.atOffset(ZoneOffset.UTC)));
                unsupported(() -> s.setObject(1, DATE.atZone(ZoneOffset.UTC), Types.TIMESTAMP));
                unsupported(() -> s.setObject(1, DATE.toString(), Types.TIMESTAMP));
                unsupported(() -> s.setObject(1, java.sql.Timestamp.valueOf(DATE)));
                unsupported(() -> s.setTimestamp(1, java.sql.Timestamp.valueOf(DATE)));
                check(s.executeUpdate() == 1);
                s.setNull(1, Types.TIMESTAMP);
                check(s.executeUpdate() == 1);
                s.setObject(1, DATE, Types.TIMESTAMP);
                check(s.executeUpdate() == 1);
                s.setObject(1, null, Types.TIMESTAMP);
                check(s.executeUpdate() == 1);
            }
        });
    }

    private static void legacy(int version, int mask) throws Exception {
        test(version, socket -> {
            prepare(socket, version, mask);
            execute(socket, 2, false);
            finish(socket, 3);
        }, port -> {
            try (var c = connect(port, version); var s = c.prepareStatement(INSERT)) {
                c.setAutoCommit(false);
                s.setNull(1, Types.NULL);
                unsupported(() -> s.setObject(1, DATE));
                unsupported(() -> s.setObject(1, DATE, Types.TIMESTAMP));
                unsupported(() -> s.setNull(1, Types.TIMESTAMP));
                unsupported(() -> s.setObject(1, null, Types.TIMESTAMP));
                check(s.executeUpdate() == 1);
            }
        });
    }

    private static void direct() throws Exception {
        test(9, socket -> {
            prepare(socket, 9, 255);
            execute(socket, 2, true);
            finish(socket, 3);
        }, port -> {
            try (var session = new V6Session(port, 5000, 9)) {
                var plan = session.prepare("insert into app.t values (:P1)");
                for (var bad : INVALID) invalid(() -> session.execute(plan, List.of(bad)));
                session.execute(plan, List.of(DATE));
                session.release(plan);
            }
        });
    }

    static void run() throws Exception {
        for (var bad : List.of(hello(8, 255), hello(9, 127), hello(9, 511),
                hello(9, 255).position(31), hello(9, 255).put((byte) 0),
                buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(9, bad);
        }
        legacy(6, 31);
        legacy(7, 63);
        legacy(8, 127);
        bindings();
        direct();
        System.out.println("OK согласование JDBC v9, привязки и локальные отказы");
    }
}
