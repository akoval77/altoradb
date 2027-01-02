package org.altoradb.jdbc;

import java.net.Socket;
import java.nio.ByteBuffer;
import java.sql.CallableStatement;
import java.sql.JDBCType;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.sql.Types;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;
import static org.altoradb.jdbc.V9PeerTest.*;

/** Проверяем вызов по кадрам P/E/R независимо от кодеков драйвера. */
final class CallPeerTest {
    private static final String CALL = "BEGIN altora.tally.add_n(?, ?); END;";
    private static final String LOCAL = " begin\n tally . ADD_N ( ? ,? ) ; end ; ";
    private static final String FUNCTION = "begin ? := altora.warehouse.free_qty(?); end;";
    private static final String LOCAL_FUNCTION = " BeGiN\r\n ?:=warehouse . FREE_QTY ( ? ) ; End ; ";
    private static final String THREE = "begin inventory.status( ?,?, ? ); end;";
    private static final String FOUR = "BEGIN altora.inventory.lookup(?, ?, ?, ?); END;";
    private static final String FIVE = "begin inventory.find_zone(?, ?, ?, ?, ?); end;";
    private static final String SIX = "begin altora.reserve_api.place(?, ?, ?, ?, ?, ?); end;";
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
        for (int i = 1; i <= 6; i++) sql = sql.replaceFirst("[?]", ":P" + i);
        check(US_ASCII.decode(body).toString().equals(sql));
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

    private static ByteBuffer functionPlan(int request) {
        // Оба слота NUMBER. P1 принимает результат, P2 передаёт единственный аргумент.
        return plan(request).put(32, (byte) 2).put(37, (byte) 1);
    }

    private static void functionInput(Socket socket, int request, Long value) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 2);
        check(e.get() == 2 && e.getInt() == Long.BYTES && e.get() == 1);
        if (value == null) check(e.get() == 0);
        else check(e.get() == 1 && e.getLong() == value);
        check(!e.hasRemaining());
    }

    private static void functionError(CallableStatement s, String code) throws SQLException {
        try {
            s.execute();
            throw new AssertionError("Ожидалась ошибка функции " + code);
        } catch (V6Session.ServerError expected) {
            check(expected.code().equals(code) && !s.isClosed());
        }
        failed(() -> s.getLong(1), "HY010");
        failed(s::wasNull, "HY010");
    }

    private static void functionValues() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, FUNCTION);
            send(socket, functionPlan(1));
            functionInput(socket, 2, WIDE);
            send(socket, number(2, WIDE - 1));
            functionInput(socket, 3, WIDE);
            send(socket, error(3, "TOO_MANY_ROWS"));
            functionInput(socket, 4, null);
            send(socket, ok(4).put((byte) 3).putInt(1).put((byte) 0));
            functionInput(socket, 5, 2L);
            send(socket, number(5, 0));
            functionInput(socket, 6, 2L);
            send(socket, error(6, "STALE_PACKAGE"));
            finish(socket, 7);
        }, port -> {
            try (var c = connect(port, 12); var s = c.prepareCall(FUNCTION)) {
                c.setAutoCommit(false);
                failed(() -> s.getLong(1), "HY010");
                failed(() -> s.getLong(2), "07009");
                failed(() -> s.setLong(1, 1), "07009");
                failed(() -> s.registerOutParameter(2, Types.NUMERIC), "07009");
                unsupported(() -> s.registerOutParameter(1, Types.VARCHAR));
                unsupported(() -> s.setString(2, "1"));
                unsupported(() -> s.setNull(2, Types.VARCHAR));
                s.setLong(2, WIDE);
                failed(s::execute, "07001");
                s.registerOutParameter(1, Types.NUMERIC);
                check(!s.execute() && s.getResultSet() == null && s.getUpdateCount() == -1);
                failed(s::wasNull, "HY010");
                check(s.getLong(1) == WIDE - 1 && !s.wasNull());
                functionError(s, "TOO_MANY_ROWS");
                s.setNull(2, Types.NUMERIC);
                check(!s.execute() && s.getLong(1) == 0 && s.wasNull());
                s.clearParameters();
                failed(() -> s.getLong(1), "HY010");
                failed(s::wasNull, "HY010");
                failed(s::execute, "07001");
                s.setLong(2, 2);
                check(!s.execute() && s.getLong(1) == 0 && !s.wasNull());
                functionError(s, "STALE_PACKAGE");
            }
        });
    }

    private static void functionForms() throws Exception {
        String missing = "begin ? := warehouse.missing(?); end;";
        test(12, socket -> {
            send(socket, hello(12, 4095));
            // Первый P идёт только для синтаксически допустимого вызова.
            prepare(socket, 1, missing);
            send(socket, error(1, "UNKNOWN_NAME"));
            prepare(socket, 2, LOCAL_FUNCTION);
            send(socket, functionPlan(2));
            functionInput(socket, 3, 1L);
            send(socket, number(3, 5));
            finish(socket, 4);
        }, port -> {
            try (var c = connect(port, 12); var statement = c.createStatement()) {
                unsupported(() -> c.prepareStatement(FUNCTION));
                unsupported(() -> statement.execute(FUNCTION));
                for (String sql : List.of("{? = call warehouse.free_qty(?)}", "begin ? := f(?); end;",
                        "begin ? := a.b.c.d(?); end;", "begin ? := dbms_output.f(?); end;",
                        "begin ? := sys.DBMS_OUTPUT.f(?); end;", "begin ? := a.b(); end;",
                        "begin ? := a.b(?, ?); end;", "begin ? := a.b(1); end;", "begin ? := a.b(:p); end;",
                        "begin :r := a.b(?); end;", "begin ? = a.b(?); end;", "begin ? : = a.b(?); end;",
                        "begin ? := a.b(? + 1); end;", "begin ? := a.b(?) + 1; end;",
                        "begin ? := a.b(?); null; end;", "begin ? := a.b(?); end",
                        "begin ? := /* x */ a.b(?); end;", "declare x number; " + FUNCTION,
                        "begin ? := " + "a".repeat(31) + ".b(?); end;", FUNCTION + CALL)) {
                    unsupported(() -> c.prepareCall(sql));
                }
                try {
                    c.prepareCall(missing).close();
                    throw new AssertionError("Потерян отказ P");
                } catch (V6Session.ServerError expected) {
                    check(expected.code().equals("UNKNOWN_NAME") && !c.isClosed());
                }
                try (var s = c.prepareCall(LOCAL_FUNCTION)) {
                    s.registerOutParameter(1, Types.NUMERIC);
                    s.setLong(2, 1);
                    check(!s.execute() && s.getLong(1) == 5 && !s.wasNull());
                }
            }
        });
    }

    private static ByteBuffer threePlan() {
        return ok(1).putLong(1).put((byte) 5).putInt(0).putInt(3)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2', 2, 'P', '3'})
                .put((byte) 2).putInt(32767).put((byte) 1).putInt(32767).put((byte) 2).putInt(0);
    }

    private static ByteBuffer fourPlan(int request) {
        return ok(request).putLong(1).put((byte) 5).putInt(0).putInt(4)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2', 2, 'P', '3', 2, 'P', '4'})
                .put((byte) 1).putInt(0).put((byte) 2).putInt(0)
                .put((byte) 1).putInt(32767).put((byte) 2).putInt(32767);
    }

    private static void three() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, THREE);
            send(socket, threePlan());
            for (int request = 2; request <= 3; request++) {
                var e = read(socket, 'E', request);
                check(e.getLong() == 1 && e.getInt() == 3 && e.get() == 2 && e.getInt() == 32767);
                check(e.get() == 1 && e.get() == 0 && e.get() == 2 && e.getInt() == 8 && !e.hasRemaining());
                send(socket, ok(request).put((byte) 3).putInt(2).put((byte) 0).put((byte) 1).putLong(-WIDE));
            }
            finish(socket, 4);
        }, port -> {
            CallableStatement s;
            try (var c = connect(port, 12)) {
                s = c.prepareCall(THREE);
                failed(() -> s.setString(1, "x"), "07009");
                failed(() -> s.getString(2), "07009");
                failed(() -> s.registerOutParameter(2, Types.VARCHAR), "07009");
                unsupported(() -> s.setLong(2, 0));
                unsupported(() -> s.setNull(2, Types.NUMERIC));
                unsupported(() -> s.registerOutParameter(1, Types.NUMERIC));
                s.registerOutParameter(3, Types.NUMERIC);
                s.registerOutParameter(1, Types.VARCHAR);
                failed(s::execute, "07001");
                s.setString(2, null);
                check(!s.execute() && s.getLong(3) == -WIDE && !s.wasNull());
                check(s.getString(1) == null && s.wasNull());
                s.clearParameters();
                failed(() -> s.getString(1), "HY010");
                failed(s::wasNull, "HY010");
                s.setNull(2, Types.VARCHAR);
                check(!s.execute() && s.getString(1) == null && s.wasNull());
                check(s.getLong(3) == -WIDE && !s.wasNull());
            }
            check(s.isClosed());
            s.close();
        });
    }

    private static void lookup(Socket socket, int request, long id, String message) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 4 && e.get() == 1 && e.get() == 1 && e.getLong() == id);
        check(e.get() == 2 && e.getInt() == 8 && e.get() == 1);
        if (message == null) {
            check(e.get() == 0);
        } else {
            var bytes = UTF_8.encode(message);
            check(e.get() == 2 && e.getInt() == bytes.remaining());
            check(e.slice(e.position(), bytes.remaining()).equals(bytes));
            e.position(e.position() + bytes.remaining());
        }
        check(e.get() == 2 && e.getInt() == 32767 && !e.hasRemaining());
    }

    private static void noResult(CallableStatement s) throws SQLException {
        failed(() -> s.getLong(2), "HY010");
        failed(() -> s.getString(4), "HY010");
        failed(s::wasNull, "HY010");
    }

    private static void four() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, FOUR);
            send(socket, fourPlan(1));
            lookup(socket, 2, WIDE, "нет");
            var text = UTF_8.encode("сок");
            send(socket, ok(2).put((byte) 3).putInt(2).put((byte) 0)
                    .put((byte) 2).putInt(text.remaining()).put(text));
            lookup(socket, 3, 0L, null);
            send(socket, ok(3).put((byte) 3).putInt(2).put((byte) 1).putLong(0).put((byte) 0));
            lookup(socket, 4, 0L, null);
            send(socket, error(4, "NO_DATA_FOUND"));
            lookup(socket, 5, 1L, null);
            send(socket, ok(5).put((byte) 3).putInt(2).put((byte) 1).putLong(WIDE).put((byte) 0));
            finish(socket, 6);
        }, port -> {
            try (var c = connect(port, 12); var s = c.prepareCall(FOUR)) {
                noResult(s);
                failed(() -> s.setString(0, ""), "07009");
                failed(() -> s.registerOutParameter(5, Types.NUMERIC), "07009");
                failed(() -> s.getLong(-1), "07009");
                failed(() -> s.setLong(2, 1), "07009");
                failed(() -> s.getString(3), "07009");
                unsupported(() -> s.setString(1, null));
                unsupported(() -> s.setString("P3", "x"));
                unsupported(() -> s.getString("P4"));
                unsupported(() -> s.setNull(3, Types.VARCHAR, "VARCHAR2"));
                unsupported(() -> s.registerOutParameter(4, JDBCType.VARCHAR));
                unsupported(() -> s.registerOutParameter(4, Types.NUMERIC));
                s.setString(3, "нет");
                s.setLong(1, WIDE);
                s.registerOutParameter(4, Types.VARCHAR);
                failed(s::execute, "07001");
                s.registerOutParameter(2, Types.NUMERIC);
                noResult(s);
                check(!s.execute());
                failed(s::wasNull, "HY010");
                check("сок".equals(s.getString(4)) && !s.wasNull());
                check(s.getLong(2) == 0 && s.wasNull());
                unsupported(() -> s.getLong(4));
                unsupported(() -> s.getString(2));
                check(s.wasNull());
                check("сок".equals(s.getString(4)) && !s.wasNull());
                s.setString(3, "a\0b");
                try {
                    s.execute();
                    throw new AssertionError("Принят NUL в привязке");
                } catch (SQLDataException expected) {
                    noResult(s);
                }
                s.setString(3, "");
                s.setLong(1, 0);
                check(!s.execute() && s.getString(4) == null && s.wasNull());
                check(s.getLong(2) == 0 && !s.wasNull());
                try {
                    s.execute();
                    throw new AssertionError("Потеряна ошибка поиска");
                } catch (V6Session.ServerError expected) {
                    check(expected.code().equals("NO_DATA_FOUND") && !c.isClosed());
                }
                noResult(s);
                s.clearParameters();
                s.setLong(1, 1);
                failed(s::execute, "07001");
                s.setNull(3, Types.VARCHAR);
                check(!s.execute() && s.getLong(2) == WIDE && !s.wasNull());
                s.clearParameters();
                noResult(s);
                s.setString(3, "");
                failed(s::execute, "07001");
            }
        });
    }

    private static ByteBuffer fivePlan() {
        return ok(1).putLong(1).put((byte) 5).putInt(0).putInt(5)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2', 2, 'P', '3', 2, 'P', '4', 2, 'P', '5'})
                .put((byte) 2).putInt(32767).put((byte) 1).putInt(0).put((byte) 1).putInt(32767)
                .put((byte) 2).putInt(0).put((byte) 1).putInt(0);
    }

    private static void five() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, FIVE);
            send(socket, fivePlan());
            var e = read(socket, 'E', 2);
            check(e.getLong() == 1 && e.getInt() == 5);
            check(e.get() == 2 && e.getInt() == 32767);
            check(e.get() == 1 && e.get() == 1 && e.getLong() == WIDE);
            var zone = "юг".getBytes(UTF_8);
            check(e.get() == 1 && e.get() == 2 && e.getInt() == zone.length);
            for (byte b : zone) check(e.get() == b);
            check(e.get() == 2 && e.getInt() == 8);
            check(e.get() == 1 && e.get() == 1 && e.getLong() == -WIDE && !e.hasRemaining());
            var text = UTF_8.encode("склад");
            send(socket, ok(2).put((byte) 3).putInt(2)
                    .put((byte) 2).putInt(text.remaining()).put(text).put((byte) 0));
            finish(socket, 3);
        }, port -> {
            try (var c = connect(port, 12); var s = c.prepareCall(FIVE)) {
                // Порядок вызова сеттеров и регистрации не определяет порядок позиций в E.
                s.registerOutParameter(4, Types.NUMERIC);
                s.setString(3, "юг");
                s.setLong(2, WIDE);
                s.registerOutParameter(1, Types.VARCHAR);
                failed(s::execute, "07001");
                failed(() -> s.registerOutParameter(5, Types.NUMERIC), "07009");
                s.setLong(5, -WIDE);
                check(!s.execute());
                check(s.getLong(4) == 0 && s.wasNull());
                check("склад".equals(s.getString(1)) && !s.wasNull());
            }
        });
    }

    private static ByteBuffer sixPlan() {
        return ok(1).putLong(1).put((byte) 5).putInt(0).putInt(6)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2', 2, 'P', '3', 2, 'P', '4', 2, 'P', '5', 2, 'P', '6'})
                .put((byte) 1).putInt(0).put((byte) 1).putInt(0).put((byte) 1).putInt(0)
                .put((byte) 2).putInt(0).put((byte) 2).putInt(0).put((byte) 2).putInt(32767);
    }

    private static void reserve(Socket socket, int request, long need) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 6);
        for (long n : new long[]{201, 1, need}) check(e.get() == 1 && e.get() == 1 && e.getLong() == n);
        check(e.get() == 2 && e.getInt() == 8);
        check(e.get() == 2 && e.getInt() == 8);
        check(e.get() == 2 && e.getInt() == 32767 && !e.hasRemaining());
    }

    private static void six() throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, SIX);
            send(socket, sixPlan());
            reserve(socket, 2, 3);
            var status = UTF_8.encode("резерв");
            send(socket, ok(2).put((byte) 3).putInt(3).put((byte) 1).putLong(1).put((byte) 1).putLong(4)
                    .put((byte) 2).putInt(status.remaining()).put(status));
            reserve(socket, 3, 1);
            send(socket, error(3, "DUPLICATE_KEY"));
            finish(socket, 4);
        }, port -> {
            try (var c = connect(port, 12); var s = c.prepareCall(SIX)) {
                c.setAutoCommit(false);
                s.setLong(1, 201);
                s.setLong(2, 1);
                s.setLong(3, 3);
                s.registerOutParameter(4, Types.NUMERIC);
                s.registerOutParameter(5, Types.NUMERIC);
                failed(s::execute, "07001");
                failed(() -> s.setLong(6, 0), "07009");
                failed(() -> s.registerOutParameter(7, Types.VARCHAR), "07009");
                unsupported(() -> s.registerOutParameter(6, Types.NUMERIC));
                s.registerOutParameter(6, Types.VARCHAR);
                check(!s.execute() && s.getUpdateCount() == -1);
                check("резерв".equals(s.getString(6)) && !s.wasNull());
                check(s.getLong(5) == 4 && !s.wasNull());
                check(s.getLong(4) == 1 && !s.wasNull());
                s.setLong(3, 1);
                try {
                    s.execute();
                    throw new AssertionError("Повторный резерв 201 не отклонён");
                } catch (V6Session.ServerError expected) {
                    check(expected.code().equals("DUPLICATE_KEY") && !c.isClosed());
                }
                failed(() -> s.getLong(4), "HY010");
                failed(() -> s.getLong(5), "HY010");
                failed(() -> s.getString(6), "HY010");
                failed(s::wasNull, "HY010");
            }
        });
    }

    private static void forms() throws Exception {
        for (int version : new int[]{6, 7, 8, 9, 10, 11}) {
            test(version, socket -> {
                send(socket, hello(version, (1 << (version - 1)) - 1));
                read(socket, 'C', 1);
                send(socket, ok(1));
            }, port -> {
                try (var c = connect(port, version)) {
                    for (String sql : List.of(CALL, THREE, FOUR, FIVE, SIX, FUNCTION, LOCAL_FUNCTION)) {
                        unsupported(() -> c.prepareCall(sql));
                    }
                }
            });
        }
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, CALL);
            send(socket, plan(1));
            check(read(socket, 'R', 2).getLong() == 1);
            send(socket, ok(2));
            prepare(socket, 3, FOUR);
            send(socket, fourPlan(3));
            check(read(socket, 'R', 4).getLong() == 1);
            send(socket, ok(4));
            prepare(socket, 5, LOCAL);
            send(socket, plan(5));
            finish(socket, 6);
        }, port -> {
            CallableStatement pending;
            try (var c = connect(port, 12)) {
                for (String sql : List.of("{call tally.add_n(?,?)}", "begin add_n(?,?); end;",
                        "begin a.b.c.d(?,?); end;", "begin a.b(?); end;", "begin a.b(:p1,:p2); end;",
                        "begin a.b(?,?,?,?,?,?,?); end;", "begin a.b(?, ?, 1, ?); end;",
                        "begin a.b(?,?,?,?,1); end;", "begin a.b(?,?,?,?,?,:p6); end;",
                        "begin dbms_output.get_line(?,?); end;", "begin sys.DBMS_OUTPUT.get_line(?,?,?); end;",
                        "begin a.b(?, 'x'); end;", "begin a.b(?, ?); a.b(?, ?); end;",
                        "begin a.b(?,?) end;", "begin a.b(?+1, ?); end;", "begin 1a.b(?,?); end;",
                        "begin " + "x".repeat(31) + ".p(?,?); end;", CALL + " commit;")) {
                    unsupported(() -> c.prepareCall(sql));
                }
                // Для обычного prepareStatement блок, как прежде, получает R и отказ.
                for (String sql : List.of(CALL, FOUR)) {
                    try {
                        c.prepareStatement(sql);
                        throw new AssertionError("Блок принят как PreparedStatement");
                    } catch (java.sql.SQLFeatureNotSupportedException expected) {
                        check(!c.isClosed());
                    }
                }
                pending = c.prepareCall(LOCAL);
                check(!pending.isClosed());
            }
            check(pending.isClosed());
        });
    }

    private static void mismatch(String sql, ByteBuffer wrong) throws Exception {
        test(12, socket -> {
            send(socket, hello(12, 4095));
            prepare(socket, 1, sql);
            send(socket, wrong);
            finish(socket, 2);
        }, port -> {
            try (var c = connect(port, 12)) {
                unsupported(() -> c.prepareCall(sql));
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
        functionValues();
        functionForms();
        three();
        four();
        five();
        six();
        forms();
        // Корректные планы с другой сигнатурой освобождаются через R.
        for (var wrong : List.of(ok(1).putLong(1).put((byte) 2).putInt(0).putInt(0),
                ok(1).putLong(1).put((byte) 5).putInt(0).putInt(0),
                plan(1).put(28, (byte) '3'), plan(1).put(31, (byte) '3'),
                plan(1).put(32, (byte) 2), plan(1).put(37, (byte) 1), plan(1).put(37, (byte) 3),
                plan(1).putInt(33, 32767), plan(1).putInt(38, 32767))) {
            mismatch(CALL, wrong);
        }
        for (var wrong : List.of(plan(1), fourPlan(1), threePlan().put(28, (byte) '3').put(34, (byte) '1'),
                threePlan().put(35, (byte) 3), threePlan().put(40, (byte) 2),
                threePlan().put(35, (byte) 1).put(45, (byte) 1))) {
            mismatch(THREE, wrong);
        }
        // Два числовых слота в обратном порядке относятся к другой форме SQL.
        mismatch(CALL, functionPlan(1));
        for (var wrong : List.of(plan(1), threePlan(),
                functionPlan(1).put(28, (byte) '3'), functionPlan(1).put(31, (byte) '3'),
                functionPlan(1).put(32, (byte) 1), functionPlan(1).put(37, (byte) 2),
                functionPlan(1).put(32, (byte) 3), functionPlan(1).put(37, (byte) 3),
                functionPlan(1).putInt(33, 32767), functionPlan(1).putInt(38, 32767))) {
            mismatch(FUNCTION, wrong);
        }
        mismatch(FOUR, threePlan());
        mismatch(FIVE, sixPlan());
        mismatch(SIX, fivePlan());
        // Повреждаем имя последнего параметра либо меняем его направление на IN OUT.
        mismatch(FIVE, fivePlan().put(40, (byte) '6'));
        mismatch(SIX, sixPlan().put(69, (byte) 3));
        // Даже для шести позиций обязательны хотя бы один IN и один OUT.
        mismatch(SIX, sixPlan().put(44, (byte) 2).put(49, (byte) 2).put(54, (byte) 2));
        mismatch(SIX, sixPlan().put(59, (byte) 1).put(64, (byte) 1).put(69, (byte) 1));
        for (var bad : List.of(plan(1).putInt(18, 1), plan(1).put(32, (byte) 0),
                plan(1).putInt(38, 8), plan(1).put(31, (byte) '1'), plan(1).position(41))) {
            broken(bad, null);
        }
        for (var bad : List.of(number(2, 1).put(9, (byte) 2), number(2, 1).putInt(10, 0),
                number(2, 1).putInt(10, 2), number(2, 1).put(14, (byte) 2), number(2, 1).position(22),
                number(2, 1).put((byte) 0), number(2, 1).put(14, (byte) 0))) {
            broken(plan(1), bad);
        }
        System.out.println("OK JDBC v12, позиционные вызовы пакетов через CallableStatement");
        System.out.println("OK JDBC v12, P1 OUT и P2 IN функции, проверка P/E/R");
    }
}
