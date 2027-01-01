package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Сверка остатков с продолжением после пропуска и прерыванием при дубликате. */
final class StockAuditServerTest {
    private static final String PROCEDURE = """
            procedure audit_stock(p_last in number, p_total out number, p_gaps out number)""";
    private static final String BODY = """
            create or replace package body altora.inventory as
              %s as
              begin
                p_total := 0;
                p_gaps := 0;
                for i in 1..p_last loop
                  declare
                    v_qty number;
                  begin
                    select qty into v_qty from altora.stock where id = i;
                    if v_qty is null or v_qty <= 0 then
                      continue;
                    end if;
                    p_total := p_total + v_qty;
                  exception
                    when no_data_found then
                      p_gaps := p_gaps + 1;
                  end;
                end loop;
              exception
                when too_many_rows then
                  p_total := null;
                  p_gaps := null;
              end;
            end;
            """.formatted(PROCEDURE);
    private static final String CALL = "begin altora.inventory.audit_stock(?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Ошибка сверки остатков через JDBC v12");
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.stock (id number, qty number)");
            check(!s.execute("create package altora.inventory as " + PROCEDURE + "; end;"));
            check(s.getWarnings() == null);
            check(!s.execute(BODY) && s.getWarnings() == null);
            check(s.executeUpdate("insert into altora.stock values (1, 3)") == 1);
            check(s.executeUpdate("insert into altora.stock values (3, null)") == 1);
            check(s.executeUpdate("insert into altora.stock values (4, 7)") == 1);
            c.commit();
        }
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(3, Types.NUMERIC);
    }

    private static void checkOut(CallableStatement p, int index, Long expected) throws SQLException {
        long value = p.getLong(index);
        boolean missing = p.wasNull();
        if (missing != (expected == null) || value != (expected == null ? 0L : expected)) {
            throw new AssertionError("Неверный результат сверки в OUT " + index);
        }
    }

    private static void audit(CallableStatement p, long last, Long total, Long gaps)
            throws SQLException {
        p.setLong(1, last);
        check(!p.execute());
        checkOut(p, 2, total);
        checkOut(p, 3, gaps);
    }

    private static void cases(Connection c, CallableStatement p) throws SQLException {
        audit(p, 4, 10L, 1L);
        audit(p, 0, 0L, 0L);
        try (var s = c.createStatement()) {
            var beforeExtra = c.setSavepoint("before_extra");
            check(s.executeUpdate("insert into altora.stock values (5, 0)") == 1);
            check(s.executeUpdate("insert into altora.stock values (6, -1)") == 1);
            audit(p, 6, 10L, 1L);
            c.rollback(beforeExtra);

            var beforeDuplicate = c.setSavepoint("before_duplicate");
            check(s.executeUpdate("insert into altora.stock values (4, 1)") == 1);
            audit(p, 4, null, null);
            c.rollback(beforeDuplicate);
            audit(p, 4, 10L, 1L);
        }
    }

    private static void replaceBody(Connection c, CallableStatement p) throws SQLException {
        try (var s = c.createStatement()) {
            check(!s.execute(BODY.replace("p_total + v_qty", "v_qty + p_total")));
            check(s.getWarnings() == null);
        }
        try {
            p.execute();
            throw new AssertionError("План пережил замену тела пакета");
        } catch (V6Session.ServerError e) {
            if (!"STALE_PACKAGE".equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 3}) {
            try {
                p.getLong(index);
                throw new AssertionError("Доступен прежний OUT " + index);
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
                register(p);
                cases(c, p);
                if (create) replaceBody(c, p);
            }
            if (create) {
                try (var fresh = c.prepareCall(CALL)) {
                    register(fresh);
                    audit(fresh, 4, 10L, 1L);
                }
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-audit-");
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
        System.out.println("OK JDBC v12, сверка остатков, откат и восстановление пакета");
    }
}
