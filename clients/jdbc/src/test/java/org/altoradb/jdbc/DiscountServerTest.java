package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Расчёт скидки через локальные подпрограммы, ошибки и повторное открытие базы. */
final class DiscountServerTest {
    private static final String PROCEDURE =
            "procedure quote(p_amount in number, p_code in number, p_net out number)";
    private static final String BODY = """
            create or replace package body altora.pricing as
              %s as
                function discounted(x in number, pct in number default 5) return number is
                begin
                  return x - x * pct / 100;
                end discounted;
                procedure apply_rate(a in number, k in number, z out number) as
                  r number;
                begin
                  select pct into r from altora.rates where code = k;
                  z := discounted(pct => r, x => a);
                exception
                  when no_data_found then z := discounted(a);
                end apply_rate;
              begin
                apply_rate(p_amount, p_code, z => p_net);
              end quote;
            end pricing;
            """.formatted(PROCEDURE);
    private static final String CALL = "begin altora.pricing.quote(?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Расчёт скидки через JDBC v12");
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.rates(code number, pct number)");
            check(!s.execute("create package altora.pricing as " + PROCEDURE + "; end pricing;"));
            check(s.getWarnings() == null);

            check(!s.execute(BODY.replace("pct => r", "absent => r")) && s.getUpdateCount() == 0);
            var warning = s.getWarnings();
            check(warning != null && "01000".equals(warning.getSQLState()));
            check("PACKAGE BODY INVALID UNKNOWN_NAME (строка 11, столбец 23)".equals(warning.getMessage()));
            try {
                c.prepareCall(CALL).close();
                throw new AssertionError("Вызов подготовлен при неверном имени аргумента");
            } catch (V6Session.ServerError e) {
                if (!"INVALID_PACKAGE".equals(e.code())) throw e;
            }
            check(!s.execute(BODY) && s.getWarnings() == null);
            check(s.executeUpdate("insert into altora.rates values (1,0)") == 1);
            check(s.executeUpdate("insert into altora.rates values (2,20)") == 1);
            check(s.executeUpdate("insert into altora.rates values (3,null)") == 1);
            c.commit();
        }
    }

    private static void quote(CallableStatement p, long code, Long expected) throws SQLException {
        p.setLong(1, 100);
        p.setLong(2, code);
        check(!p.execute());
        long net = p.getLong(3);
        boolean missing = p.wasNull();
        check(missing == (expected == null));
        check(net == (expected == null ? 0L : expected));
    }

    private static void reject(CallableStatement p, long amount, long code, String error)
            throws SQLException {
        p.setLong(1, amount);
        p.setLong(2, code);
        try {
            p.execute();
            throw new AssertionError("Ожидался отказ " + error);
        } catch (V6Session.ServerError e) {
            if (!error.equals(e.code())) throw e;
        }
        try {
            p.getLong(3);
            throw new AssertionError("Доступен прежний OUT после " + error);
        } catch (SQLException e) {
            if (!"HY010".equals(e.getSQLState())) throw e;
        }
    }

    private static void cases(Connection c, CallableStatement p) throws SQLException {
        quote(p, 9, 95L);
        quote(p, 1, 100L);
        quote(p, 2, 80L);
        quote(p, 3, null);
        reject(p, 99, 9, "FRACTIONAL_RESULT");
        quote(p, 2, 80L);
        try (var s = c.createStatement()) {
            var before = c.setSavepoint("before_duplicate");
            check(s.executeUpdate("insert into altora.rates values (2,10)") == 1);
            reject(p, 100, 2, "TOO_MANY_ROWS");
            c.rollback(before);
            quote(p, 2, 80L);
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var c = connect(port, 12)) {
            c.setAutoCommit(false);
            if (create) install(c);
            try (var p = c.prepareCall(CALL)) {
                p.registerOutParameter(3, Types.NUMERIC);
                cases(c, p);
                if (create) {
                    try (var s = c.createStatement()) {
                        check(!s.execute(BODY.replace("x * pct", "pct * x")));
                        check(s.getWarnings() == null);
                    }
                    reject(p, 100, 2, "STALE_PACKAGE");
                }
            }
            if (create) {
                try (var fresh = c.prepareCall(CALL)) {
                    fresh.registerOutParameter(3, Types.NUMERIC);
                    quote(fresh, 2, 80L);
                }
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-discount-");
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
        System.out.println("OK JDBC v12, локальные подпрограммы, скидки и восстановление пакета");
    }
}
