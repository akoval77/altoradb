package org.altoradb.jdbc;

import java.net.Socket;
import java.nio.ByteBuffer;
import java.sql.CallableStatement;
import java.sql.JDBCType;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.Types;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;
import static org.altoradb.jdbc.V9PeerTest.*;

/** Проверяем вызов по кадрам P/E/R независимо от кодеков драйвера. */
final class CallPeerTest {
    private static final String CALL = "BEGIN altora.tally.add_n(?, ?); END;";
    private static final String LOCAL = " begin\n tally . ADD_N ( ? ,? ) ; end ; ";
    private static final long WIDE = 1L << 40;

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта CallableStatement");
    }

    private static void failed(Action action, String state) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Не получен отказ CallableStatement");
        } catch (SQLException expected) {
            check(state.equals(expected.getSQLState()));
        }
    }

    private static void prepare(Socket socket, int request, String sql) throws Exception {
        var body = read(socket, 'P', request);
        check(US_ASCII.decode(body).toString().equals(sql.replaceFirst("[?]", ":P1").replaceFirst("[?]", ":P2")));
    }

    private static ByteBuffer plan(int request) {
        return ok(request).putLong(1).put((byte) 5).putInt(0).putInt(2)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2'})
                .put((byte) 1).putInt(0).put((byte) 2).putInt(0);
    }

    private static void execute(Socket socket, int request, Long value) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 2 && e.get() == 1);
        if (value == null) check(e.get() == 0);
        else check(e.get() == 1 && e.getLong() == value);
        check(e.get() == 2 && e.getInt() == 8 && !e.hasRemaining());
    }

    private static ByteBuffer number(int request, long n) {
        return ok(request).put((byte) 3).putInt(1).put((byte) 1).putLong(n);
    }

    private static void values() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, CALL);
            send(socket, plan(1));
            execute(socket, 2, WIDE);
            send(socket, number(2, -WIDE));
            execute(socket, 3, WIDE);
            send(socket, error(3, "STALE_PACKAGE"));
            execute(socket, 4, null);
            send(socket, ok(4).put((byte) 3).putInt(1).put((byte) 0));
            execute(socket, 5, Long.MIN_VALUE);
            send(socket, number(5, 0));
            finish(socket, 6);
        }, port -> {
            try (var c = connect(port, 12); var s = c.prepareCall(CALL)) {
                check(c.getAutoCommit() && s.getConnection() == c);
                failed(() -> s.getLong(2), "HY010");
                failed(s::wasNull, "HY010");
                failed(() -> s.setLong(2, 1), "07009");
                failed(() -> s.setNull(2, Types.NUMERIC), "07009");
                failed(() -> s.registerOutParameter(1, Types.NUMERIC), "07009");
                unsupported(() -> s.registerOutParameter(2, Types.VARCHAR));
                unsupported(() -> s.registerOutParameter(2, Types.NUMERIC, 1));
                unsupported(() -> s.registerOutParameter(2, JDBCType.NUMERIC));
                unsupported(() -> s.registerOutParameter("P2", Types.NUMERIC));
                unsupported(() -> s.setLong("P1", 1));
                unsupported(() -> s.setNull(1, Types.VARCHAR));
                unsupported(() -> s.execute(CALL));
                s.setLong(1, WIDE);
                failed(s::execute, "07001");
                s.registerOutParameter(2, Types.NUMERIC);
                check(!s.execute() && s.getResultSet() == null && s.getUpdateCount() == -1);
                failed(s::wasNull, "HY010");
                failed(() -> s.getLong(1), "07009");
                unsupported(() -> s.getLong("P2"));
                check(s.getLong(2) == -WIDE && !s.wasNull());
                try {
                    s.execute();
                    throw new AssertionError("Потеряна ошибка E");
                } catch (V6Session.ServerError expected) {
                    check(expected.code().equals("STALE_PACKAGE") && !c.isClosed());
                }
                failed(() -> s.getLong(2), "HY010");
                failed(s::wasNull, "HY010");
                s.setNull(1, Types.NUMERIC);
                check(!s.execute() && s.getLong(2) == 0 && s.wasNull());
                s.clearParameters();
                failed(s::execute, "07001");
                failed(() -> s.getLong(2), "HY010");
                s.setLong(1, Long.MIN_VALUE);
                check(!s.execute() && s.getLong(2) == 0 && !s.wasNull());
            }
        });
    }

    private static void forms() throws Exception {
        test(11, socket -> {
            send(socket, hello(11, 1023));
            read(socket, 'C', 1);
            send(socket, ok(1));
        }, port -> {
            try (var c = connect(port, 11)) {
                unsupported(() -> c.prepareCall(CALL));
            }
        });
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, CALL);
            send(socket, plan(1));
            check(read(socket, 'R', 2).getLong() == 1);
            send(socket, ok(2));
            prepare(socket, 3, LOCAL);
            send(socket, plan(3));
            finish(socket, 4);
        }, port -> {
            CallableStatement pending;
            try (var c = connect(port, 12)) {
                for (String sql : List.of("{call tally.add_n(?,?)}", "begin add_n(?,?); end;",
                        "begin a.b.c.d(?,?); end;", "begin a.b(?, ?, ?); end;", "begin a.b(:p1,:p2); end;",
                        "begin a.b(?, 'x'); end;", "begin a.b(?, ?); a.b(?, ?); end;",
                        "begin a.b(?,?) end;", "begin a.b(?+1, ?); end;", "begin 1a.b(?,?); end;",
                        "begin " + "x".repeat(31) + ".p(?,?); end;", CALL + " commit;")) {
                    unsupported(() -> c.prepareCall(sql));
                }
                // Для обычного prepareStatement блок, как прежде, получает R и отказ.
                try {
                    c.prepareStatement(CALL);
                    throw new AssertionError("Блок принят как PreparedStatement");
                } catch (java.sql.SQLFeatureNotSupportedException expected) {
                    check(!c.isClosed());
                }
                pending = c.prepareCall(LOCAL);
                check(!pending.isClosed());
            }
            check(pending.isClosed());
        });
    }

    private static void mismatch(ByteBuffer wrong) throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, CALL);
            send(socket, wrong);
            finish(socket, 2);
        }, port -> {
            try (var c = connect(port, 12)) {
                unsupported(() -> c.prepareCall(CALL));
                check(!c.isClosed());
            }
        });
    }

    private static void broken(ByteBuffer preparation, ByteBuffer result) throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, CALL);
            send(socket, preparation);
            if (result != null) {
                execute(socket, 2, WIDE);
                send(socket, result);
            }
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var c = connect(port, 12)) {
                try (var s = c.prepareCall(CALL)) {
                    s.setLong(1, WIDE);
                    s.registerOutParameter(2, Types.NUMERIC);
                    s.execute();
                    throw new AssertionError("Принят повреждённый ответ");
                } catch (SQLNonTransientConnectionException expected) {
                    check("08006".equals(expected.getSQLState()) && c.isClosed());
                }
            }
        });
    }

    static void run() throws Exception {
        values();
        forms();
        // Корректные планы с другой сигнатурой освобождаются через R.
        for (var wrong : List.of(ok(1).putLong(1).put((byte) 2).putInt(0).putInt(0),
                ok(1).putLong(1).put((byte) 5).putInt(0).putInt(0),
                plan(1).put(28, (byte) '3'), plan(1).put(31, (byte) '3'),
                plan(1).put(32, (byte) 2), plan(1).put(37, (byte) 1), plan(1).put(37, (byte) 3),
                plan(1).putInt(33, 32767), plan(1).putInt(38, 32767))) {
            mismatch(wrong);
        }
        for (var bad : List.of(plan(1).putInt(18, 1), plan(1).put(32, (byte) 0),
                plan(1).putInt(38, 8), plan(1).put(31, (byte) '1'), plan(1).position(41))) {
            broken(bad, null);
        }
        for (var bad : List.of(number(2, 1).put(9, (byte) 2), number(2, 1).putInt(10, 0),
                number(2, 1).putInt(10, 2), number(2, 1).put(14, (byte) 2), number(2, 1).position(22),
                number(2, 1).put((byte) 0), number(2, 1).put(14, (byte) 0))) {
            broken(plan(1), bad);
        }
        System.out.println("OK JDBC v12, числовой вызов пакета через CallableStatement");
    }
}
