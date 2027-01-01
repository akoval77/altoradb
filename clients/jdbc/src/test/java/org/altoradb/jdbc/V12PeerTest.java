package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.time.LocalDateTime;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.*;
import static org.altoradb.jdbc.V9PeerTest.*;

final class V12PeerTest {
    private static final String SPEC = "-- ? :x\r\n CREATE /* тело */ Package altora.tally AS\n"
            + " PROCEDURE add_n(x IN NUMBER, total OUT NUMBER); END; ";
    private static final String BODY = "create OR /* ? */ replace package BODY altora.tally AS\n"
            + "n NUMBER := 0; procedure add_n(x in number, total in number) AS\n"
            + "begin n := n + x; dbms_output.put_line('a''? :p'); end; end;";
    private static final String COMPILE = "ALTER /* */ PACKAGE altora.tally COMPILE BODY";
    private static final String TABLE = "create /* package */ table app.t (id number)";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v12");
    }

    private static void sql(Socket socket, char opcode, int id, String text) throws Exception {
        check(read(socket, opcode, id).equals(ByteBuffer.wrap(text.getBytes(UTF_8))));
    }

    private static ByteBuffer invalidBody(int id) {
        return ok(id).put(new byte[]{2, 1}).putInt(2).putInt(42).put("DIRECTION_MISMATCH".getBytes(US_ASCII));
    }

    private static void forgotten(Action rollback) throws SQLException {
        try {
            rollback.run();
            throw new AssertionError("Сохранена точка после публикации");
        } catch (SQLException e) {
            check("3B001".equals(e.getSQLState()));
        }
    }

    private static void publication() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            transaction(socket, 1, "SAVEPOINT A");
            send(socket, ok(1));
            sql(socket, 'G', 2, SPEC);
            send(socket, ok(2).put(new byte[]{1, 0}));
            transaction(socket, 3, "SAVEPOINT B");
            send(socket, ok(3));
            sql(socket, 'G', 4, BODY);
            send(socket, invalidBody(4));
            sql(socket, 'G', 5, COMPILE);
            send(socket, invalidBody(5));
            sql(socket, 'D', 6, TABLE);
            send(socket, ok(6));
            sql(socket, 'G', 7, "alter package p compile specification;");
            send(socket, ok(7).put(new byte[]{1, 1}).putInt(1).putInt(9).put("DUPLICATE_NAME".getBytes(US_ASCII)));
            read(socket, 'C', 8);
            send(socket, ok(8));
        }, port -> {
            try (var c = connect(port, 12); var s = c.createStatement()) {
                c.setAutoCommit(false);
                unsupported(() -> s.execute(BODY.replace("n + x", "n + :p")));
                unsupported(() -> c.prepareStatement(BODY.replace("n + x", "n + ?")));
                unsupported(() -> s.execute(COMPILE + " ?"));
                unsupported(() -> s.execute(TABLE + " := 1"));
                unsupported(() -> s.execute("begin a := 1; end;"));
                var a = c.setSavepoint("a");
                check(!s.execute(SPEC) && s.getUpdateCount() == 0 && s.getWarnings() == null);
                forgotten(() -> c.rollback(a));
                var b = c.setSavepoint("b");
                check(!s.execute(BODY) && s.getUpdateCount() == 0 && s.getResultSet() == null);
                forgotten(() -> c.rollback(b));
                var warning = s.getWarnings();
                check(warning != null && warning.getNextWarning() == null && c.getWarnings() == null);
                String message = warning.getMessage();
                check(message.contains("BODY") && message.contains("DIRECTION_MISMATCH")
                        && message.contains("строка 2") && message.contains("столбец 42"));
                s.clearWarnings();
                check(s.getWarnings() == null);
                check(s.executeUpdate(COMPILE) == 0 && s.getWarnings() != null);
                check(!s.execute(TABLE) && s.getWarnings() == null);
                try (var p = c.prepareStatement("alter package p compile specification;")) {
                    check(!p.execute() && p.getWarnings().getMessage().contains("SPECIFICATION"));
                    check(s.getWarnings() == null);
                }
            }
        });
    }

    private static void limits() throws Exception {
        String prefix = SPEC + "-- ";
        String full = prefix + " ".repeat(65536 - prefix.getBytes(UTF_8).length);
        test(12, socket -> {
            send(socket, hello(12, 4095));
            sql(socket, 'G', 1, full);
            send(socket, ok(1).put(new byte[]{1, 0}));
            read(socket, 'C', 2);
            send(socket, ok(2));
        }, port -> {
            try (var c = connect(port, 12); var s = c.createStatement()) {
                for (String bad : List.of(full + " ", prefix + "\uD800", prefix + "\0")) {
                    try {
                        s.execute(bad);
                        throw new AssertionError("Отправлен недопустимый текст пакета");
                    } catch (SQLDataException expected) {
                        check(!c.isClosed());
                    }
                }
                check(!s.execute(full));
            }
        });
    }

    private static void rejected(Action action, String code) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Потеряна ошибка DDL");
        } catch (V6Session.ServerError e) {
            check(code.equals(e.code()));
        }
    }

    private static void errors() throws Exception {
        String syntaxError = SPEC + "drop table app.t";
        test(12, socket -> {
            send(socket, hello(12, 4095));
            sql(socket, 'G', 1, BODY);
            send(socket, invalidBody(1));
            transaction(socket, 2, "SAVEPOINT A");
            send(socket, ok(2));
            sql(socket, 'G', 3, syntaxError);
            send(socket, error(3, "SYNTAX"));
            transaction(socket, 4, "ROLLBACK TO A");
            send(socket, ok(4));
            sql(socket, 'G', 5, SPEC);
            send(socket, error(5, "PACKAGE_EXISTS"));
            transaction(socket, 6, "ROLLBACK TO A");
            send(socket, error(6, "NO_SAVEPOINT"));
            read(socket, 'C', 7);
            send(socket, ok(7));
        }, port -> {
            try (var c = connect(port, 12); var s = c.createStatement()) {
                c.setAutoCommit(false);
                check(!s.execute(BODY) && s.getWarnings() != null);
                var a = c.setSavepoint("a");
                rejected(() -> s.execute(syntaxError), "SYNTAX");
                check(s.getWarnings() == null);
                c.rollback(a);
                rejected(() -> s.execute(SPEC), "PACKAGE_EXISTS");
                check(s.getUpdateCount() == -1 && s.getWarnings() == null);
                rejected(() -> c.rollback(a), "NO_SAVEPOINT");
                forgotten(() -> c.rollback(a));
            }
        });
    }

    private static ByteBuffer invalidSpec() {
        return invalidBody(1).put(9, (byte) 1);
    }

    private static void parts() throws Exception {
        String qualified = SPEC.replace("altora.", "BODY /* схема */ .");
        String body = BODY.replace("BODY altora.", "BODY /* тело */ BODY.");
        String compile = "alter package body /* схема */ .tally compile /* часть */ body;";
        test(12, socket -> {
            send(socket, hello(12, 4095));
            sql(socket, 'G', 1, qualified);
            send(socket, ok(1).put(new byte[]{1, 0}));
            sql(socket, 'G', 2, body);
            send(socket, ok(2).put(new byte[]{2, 0}));
            sql(socket, 'G', 3, compile);
            send(socket, invalidBody(3).putInt(11, 1024));
            read(socket, 'C', 4);
            send(socket, ok(4));
        }, port -> {
            try (var c = connect(port, 12); var s = c.createStatement()) {
                check(!s.execute(qualified) && s.getWarnings() == null);
                check(!s.execute(body) && s.getWarnings() == null);
                check(!s.execute(compile) && s.getWarnings().getMessage().contains("1024"));
            }
        });
    }

    private static void broken(ByteBuffer reply) throws Exception {
        broken(SPEC, reply);
    }

    private static void broken(String source, ByteBuffer reply) throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            sql(socket, 'G', 1, source);
            if (reply == null) socket.shutdownOutput();
            else send(socket, reply);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var c = connect(port, 12); var s = c.createStatement()) {
                try {
                    s.execute(source);
                    throw new AssertionError("Принят неверный ответ G");
                } catch (SQLNonTransientConnectionException e) {
                    check("08006".equals(e.getSQLState()) && c.isClosed() && s.isClosed());
                }
            }
        });
    }

    private static void compatibility() throws Exception {
        test(11, socket -> {
            send(socket, hello(11, 1023));
            sql(socket, 'D', 1, SPEC);
            send(socket, error(1, "SYNTAX"));
            read(socket, 'C', 2);
            send(socket, ok(2));
        }, port -> {
            try (var c = connect(port, 11); var s = c.createStatement()) {
                unsupported(() -> s.execute(BODY));
                rejected(() -> s.execute(SPEC), "SYNTAX");
            }
        });
        test(12, socket -> {
            send(socket, hello(12, 4095));
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 4).putInt(0).putInt(2)
                    .put(new byte[]{2, 'P', '1', 2, 'P', '2'}));
            var e = read(socket, 'E', 2);
            check(e.getLong() == 1 && e.getInt() == 2 && e.get() == 4 && e.getShort() == 2024);
            check(e.get() == 2 && e.get() == 29 && e.get() == 1 && e.get() == 2 && e.get() == 3);
            V10PeerTest.number(e, BigDecimal.TEN);
            check(!e.hasRemaining());
            send(socket, ok(2).put((byte) 2).putLong(1));
            finish(socket, 3);
        }, port -> {
            try (var c = connect(port, 12); var p = c.prepareStatement("delete from app.t where d=? and n=?")) {
                c.setAutoCommit(false);
                p.setObject(1, LocalDateTime.of(2024, 2, 29, 1, 2, 3));
                p.setBigDecimal(2, BigDecimal.TEN);
                check(p.executeUpdate() == 1);
            }
        });
    }

    static void run() throws Exception {
        for (var bad : List.of(hello(11, 4095), hello(12, 2047), hello(12, 4095 ^ 512),
                hello(12, 4095 ^ 1024), hello(12, 8191), hello(12, 4095).position(31),
                hello(12, 4095).put((byte) 0), buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(12, bad);
        }
        publication();
        limits();
        errors();
        compatibility();
        parts();
        broken(null);
        broken(invalidBody(1));
        broken(ok(1).put(new byte[]{2, 0}));
        broken(BODY, invalidSpec());
        broken(COMPILE, ok(1).put(new byte[]{1, 0}));
        broken(COMPILE, invalidBody(1).putInt(11, -1));
        broken(COMPILE, invalidBody(1).putInt(15, -1));
        for (var bad : List.of(ok(2).put(new byte[]{1, 0}), ok(1), ok(1).put(new byte[]{0, 0}),
                ok(1).put(new byte[]{3, 1}), ok(1).put(new byte[]{1, 2}), ok(1).put(new byte[]{1, 0, 0}),
                ok(1).put(new byte[]{1, 1}).putInt(1), ok(1).put(new byte[]{1, 1}).putInt(1).putInt(1),
                invalidSpec().putInt(11, 0), invalidSpec().putInt(15, 0), invalidSpec().put((byte) 255),
                invalidSpec().putInt(11, -1), invalidSpec().putInt(15, -1),
                invalidSpec().putInt(11, 65537).putInt(15, 2),
                invalidSpec().put("A".repeat(40).getBytes(US_ASCII)))) {
            broken(bad);
        }
        System.out.println("OK JDBC v12, публикация пакетов, предупреждения и отказы");
    }
}
