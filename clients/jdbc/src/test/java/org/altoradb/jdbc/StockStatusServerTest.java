package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Один план поиска остатка для всех исходов, откатов и повтора после ошибки. */
final class StockStatusServerTest {
    private static final String LOOKUP =
            "procedure lookup(k in number, amount out number, status out varchar2(16))";
    private static final String BODY = """
            create package body altora.stock_status as
              %s as
              begin
                select qty into amount from altora.stock where id = k;
                status := 'found';
              exception
                when too_many_rows then amount := null; status := 'many';
                when no_data_found then amount := null; status := 'missing';
              end;
            end;
            """.formatted(LOOKUP);
    private static final String CALL = "begin altora.stock_status.lookup(?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неверный результат поиска остатка");
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.stock(id number, qty number)");
            check(!s.execute("create package altora.stock_status as " + LOOKUP + "; end;"));
            check(s.getWarnings() == null);
            check(!s.execute(BODY) && s.getWarnings() == null);
            for (var row : new String[]{"1,7", "2,0", "3,null", "4,2", "4,3"}) {
                check(s.executeUpdate("insert into altora.stock values (" + row + ")") == 1);
            }
            c.commit();
        }
    }

    private static void lookup(CallableStatement p, long key, Long amount, String status)
            throws SQLException {
        p.setLong(1, key);
        check(!p.execute());
        long actual = p.getLong(2);
        check(p.wasNull() == (amount == null));
        check(actual == (amount == null ? 0 : amount));
        check(status.equals(p.getString(3)) && !p.wasNull());
    }

    private static void rejectNullKey(CallableStatement p) throws SQLException {
        p.setNull(1, Types.NUMERIC);
        try {
            p.execute();
            throw new AssertionError("Ожидался отказ TYPE_MISMATCH");
        } catch (V6Session.ServerError e) {
            if (!"TYPE_MISMATCH".equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 3}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("Доступен прежний OUT " + index);
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void changes(Connection c, CallableStatement p) throws SQLException {
        try (var s = c.createStatement()) {
            var beforeDelete = c.setSavepoint("D");
            check(s.executeUpdate("delete from altora.stock where id = 1") == 1);
            lookup(p, 1, null, "missing");
            c.rollback(beforeDelete);
            lookup(p, 1, 7L, "found");

            var beforeInsert = c.setSavepoint("I");
            check(s.executeUpdate("insert into altora.stock values (1,8)") == 1);
            lookup(p, 1, null, "many");
            c.rollback(beforeInsert);
            lookup(p, 1, 7L, "found");
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var c = connect(port, 12)) {
            c.setAutoCommit(false);
            if (create) install(c);
            try (var p = c.prepareCall(CALL)) {
                p.registerOutParameter(2, Types.NUMERIC);
                p.registerOutParameter(3, Types.VARCHAR);
                lookup(p, 1, 7L, "found");
                lookup(p, 9, null, "missing");
                lookup(p, 1, 7L, "found");
                lookup(p, 4, null, "many");
                lookup(p, 2, 0L, "found");
                lookup(p, 3, null, "found");
                lookup(p, 1, 7L, "found");
                if (create) changes(c, p);
                rejectNullKey(p);
                lookup(p, 1, 7L, "found");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-status-");
        try {
            String db = root.resolve("catalog").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), port -> verify(port, true));
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> verify(port, false));
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, исходы поиска остатка, откат и перезапуск");
    }
}
