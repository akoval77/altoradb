package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Проверки курсорного FOR на разреженных остатках и повторяющихся ключах. */
final class StockCursorServerTest {
    private static final String SIGNATURE =
            "procedure totals(p_last in number, p_rows out number, p_total out number, p_first out number)";
    private static final String BODY = """
            create or replace package body altora.stock_cursor as
              %s as
              begin
                p_rows := 0;
                p_total := 0;
                p_first := null;
                if p_last is not null then
                  for r in (select id, qty from altora.stock where id <= p_last order by id asc) loop
                    if p_rows = 0 then
                      p_first := r.id;
                    end if;
                    p_rows := p_rows + 1;
                    if r.qty is null then
                      continue;
                    end if;
                    p_total := p_total + r.qty;
                  end loop;
                end if;
              end totals;
            end stock_cursor;
            """.formatted(SIGNATURE);
    private static final String CALL = "begin altora.stock_cursor.totals(?, ?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Курсорный FOR через JDBC v12");
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.stock(id number, qty number)");
            check(!s.execute("create package altora.stock_cursor as " + SIGNATURE + "; end stock_cursor;"));
            check(s.getWarnings() == null);
            check(!s.execute(BODY.replace("r.id;", "r.absent;")) && s.getUpdateCount() == 0);
            var warning = s.getWarnings();
            check(warning != null && "01000".equals(warning.getSQLState()));
            check(warning.getMessage().startsWith("PACKAGE BODY INVALID UNKNOWN_NAME "));
            check(!s.execute(BODY) && s.getWarnings() == null);
            for (String row : new String[]{"4,7", "9,null", "1,3", "12,0", "1000000,-1"}) {
                check(s.executeUpdate("insert into altora.stock values (" + row + ")") == 1);
            }
            c.commit();
        }
    }

    private static void checkOut(CallableStatement p, int index, Long expected) throws SQLException {
        long value = p.getLong(index);
        boolean missing = p.wasNull();
        if (missing != (expected == null) || value != (expected == null ? 0L : expected)) {
            throw new AssertionError("Неверное значение OUT " + index);
        }
    }

    private static void totals(CallableStatement p, Long last, long rows, long total, Long first)
            throws SQLException {
        if (last == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, last);
        check(!p.execute());
        checkOut(p, 2, rows);
        checkOut(p, 3, total);
        checkOut(p, 4, first);
    }

    private static void cases(Connection c, CallableStatement p, boolean ascending) throws SQLException {
        for (int i = 2; i <= 4; i++) p.registerOutParameter(i, Types.NUMERIC);
        totals(p, 4L, 2, 10, ascending ? 1L : 4L);
        totals(p, null, 0, 0, null);
        totals(p, 0L, 0, 0, null);
        totals(p, 1L, 1, 3, 1L);
        totals(p, 9L, 3, 10, ascending ? 1L : 9L);
        totals(p, 12L, 4, 10, ascending ? 1L : 12L);
        totals(p, 1000000L, 5, 9, ascending ? 1L : 1000000L);
        try (var s = c.createStatement()) {
            var before = c.setSavepoint("before_extra");
            check(s.executeUpdate("insert into altora.stock values (4,2)") == 1);
            totals(p, 4L, 3, 12, ascending ? 1L : 4L);
            c.rollback(before);
            totals(p, 4L, 2, 10, ascending ? 1L : 4L);
        }
    }

    private static void replaceBody(Connection c, CallableStatement p) throws SQLException {
        try (var s = c.createStatement()) {
            check(!s.execute(BODY.replace("id asc", "id desc")) && s.getWarnings() == null);
        }
        try {
            p.execute();
            throw new AssertionError("План пережил замену тела пакета");
        } catch (V6Session.ServerError e) {
            if (!"STALE_PACKAGE".equals(e.code())) throw e;
        }
        for (int i = 2; i <= 4; i++) {
            try {
                p.getLong(i);
                throw new AssertionError("Доступен прежний OUT " + i);
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var c = connect(port, 12)) {
            c.setAutoCommit(false);
            if (create) install(c);
            try (var p = c.prepareCall(CALL)) {
                cases(c, p, create);
                if (create) replaceBody(c, p);
            }
            if (create) {
                try (var fresh = c.prepareCall(CALL)) {
                    cases(c, fresh, false);
                }
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-cursor-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), port -> verify(port, true));
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> verify(port, false));
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, курсорный FOR, откат и восстановление пакета");
    }
}
