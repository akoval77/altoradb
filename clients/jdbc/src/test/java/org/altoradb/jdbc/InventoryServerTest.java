package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Вызов SELECT INTO из двух сессий с независимыми снимками и планами. */
final class InventoryServerTest {
    private static final String LOOKUP = """
            procedure lookup(p_id in number, p_qty out number, p_empty in varchar2(16),
                             p_text out varchar2(16))""";
    private static final String LABEL =
            "procedure get_label(p_text out varchar2(16), p_id in number, p_qty out number)";
    private static final String SPEC = "create package altora.inventory as "
            + LOOKUP + "; " + LABEL + "; end;";
    private static final String BODY = """
            create package body altora.inventory as
              %s as
                v_qty number;
                v_label varchar2(16);
              begin
                select qty, label into v_qty, v_label from altora.stock where id = p_id;
                p_qty := v_qty;
                if v_qty = 0 then p_text := p_empty; else p_text := v_label; end if;
              end;
              %s as
              begin
                select label, qty into p_text, p_qty from altora.stock where id = p_id;
              end;
            end;
            """.formatted(LOOKUP, LABEL);
    private static final String CALL = "begin altora.inventory.lookup(?, ?, ?, ?); end;";
    private static final String UPDATE = "update altora.stock set qty = 0 where id = 1";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неверный результат процедуры чтения остатка");
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getWarnings() == null);
    }

    private static CallableStatement prepare(Connection c) throws SQLException {
        var call = c.prepareCall(CALL);
        call.registerOutParameter(4, Types.VARCHAR);
        call.registerOutParameter(2, Types.NUMERIC);
        return call;
    }

    private static void lookup(CallableStatement p, long id, String empty, Long qty, String text)
            throws SQLException {
        p.setLong(1, id);
        if (empty == null) p.setNull(3, Types.VARCHAR);
        else p.setString(3, empty);
        check(!p.execute());
        check(Objects.equals(p.getString(4), text) && p.wasNull() == (text == null));
        check(p.getLong(2) == (qty == null ? 0 : qty) && p.wasNull() == (qty == null));
    }

    private static void reject(CallableStatement p, long id, String message, String code) throws SQLException {
        p.setLong(1, id);
        p.setString(3, message);
        try {
            p.execute();
            throw new AssertionError("Ожидался отказ " + code);
        } catch (V6Session.ServerError e) {
            if (!e.code().equals(code)) throw e;
        }
        try {
            p.getString(4);
            throw new AssertionError("Сохранился прежний OUT");
        } catch (SQLException e) {
            if (!"HY010".equals(e.getSQLState())) throw e;
        }
    }

    private static void verifyLabel(Connection c) throws SQLException {
        try (var p = c.prepareCall("begin inventory.get_label(?, ?, ?); end;")) {
            p.registerOutParameter(1, Types.VARCHAR);
            p.registerOutParameter(3, Types.NUMERIC);
            p.setLong(2, 3);
            check(!p.execute());
            check(p.getLong(3) == 0 && p.wasNull());
            check("сок".equals(p.getString(1)) && !p.wasNull());
        }
    }

    private static void install(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12); var s = a.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            ddl(s, "create table altora.stock(id number, qty number, label varchar2(16))");
            ddl(s, SPEC);
            ddl(s, BODY);
            check(s.executeUpdate("insert into altora.stock values (1,7,'чай')") == 1);
            check(s.executeUpdate("insert into altora.stock values (2,0,'кофе')") == 1);
            check(s.executeUpdate("insert into altora.stock values (3,null,'сок')") == 1);
            a.commit();
            verifyLabel(b);
            try (var first = prepare(a); var second = prepare(b)) {
                lookup(first, 1, "нет", 7L, "чай");
                lookup(first, 2, "нет", 0L, "нет");
                lookup(first, 3, "нет", null, "сок");
                lookup(first, 2, "", 0L, null);
                lookup(first, 2, null, 0L, null);
                String exact = "я".repeat(8);
                lookup(first, 2, exact, 0L, exact);
                reject(first, 2, exact + "x", "STRING_LENGTH");
                var point = a.setSavepoint("S");
                check(s.executeUpdate(UPDATE) == 1);
                lookup(first, 1, "нет", 0L, "нет");
                lookup(second, 1, "нет", 7L, "чай");
                reject(first, 9, "нет", "NO_DATA_FOUND");
                a.rollback(point);
                lookup(first, 1, "нет", 7L, "чай");
                check(s.executeUpdate(UPDATE) == 1);
                a.commit();
                lookup(second, 1, "нет", 0L, "нет");
                ddl(s, BODY.replace("create package", "create or replace package"));
                reject(second, 1, "нет", "STALE_PACKAGE");
            }
            try (var fresh = prepare(b)) {
                lookup(fresh, 1, "нет", 0L, "нет");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-inventory-");
        try {
            String db = root.resolve("catalog").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), InventoryServerTest::install);
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> {
                try (var c = connect(port, 12); var p = prepare(c)) {
                    c.setAutoCommit(false);
                    lookup(p, 1, "нет", 0L, "нет");
                    verifyLabel(c);
                }
            });
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, SELECT INTO, NUMBER и VARCHAR2, две сессии и перезапуск");
    }
}
