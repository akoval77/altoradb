package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Выбор склада с учётом блокировки, остатка и ожидаемого поступления. */
final class FulfillmentServerTest {
    private static final String PROCEDURE = """
            procedure first_site(p_last in number, p_id out number,
                                 p_need in number, p_mode out varchar2(16))""";
    private static final String BODY = """
            create or replace package body altora.fulfillment as
              %s as
                v_id number := 1;
                v_qty number;
                v_hold number;
                v_due number;
              begin
                while p_id is null and v_id <= p_last loop
                  exit when p_need is null or p_need <= 0;
                  select qty, hold, due into v_qty, v_hold, v_due
                    from altora.sites where id = v_id;
                  if not (v_qty < p_need or v_hold > 0) then
                    p_id := v_id;
                    p_mode := 'сейчас';
                  elsif v_hold = 0 and (v_qty is null and v_due >= p_need
                                       or v_qty + v_due >= p_need) then
                    p_id := v_id;
                    p_mode := '%s';
                  else
                    v_id := v_id + 1;
                  end if;
                end loop;
              exception
                when no_data_found then
                  p_mode := 'пропуск';
                when too_many_rows then
                  p_mode := 'дубль';
              end;
            end;
            """;
    private static final String CALL = "begin altora.fulfillment.first_site(?, ?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Ошибка выбора склада через JDBC v12");
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(4, Types.VARCHAR);
    }

    private static void search(CallableStatement p, Long last, Long need,
                               Long expectedId, String expectedMode) throws SQLException {
        if (last == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, last);
        if (need == null) p.setNull(3, Types.NUMERIC);
        else p.setLong(3, need);
        check(!p.execute());
        long id = p.getLong(2);
        check(p.wasNull() == (expectedId == null));
        check(id == (expectedId == null ? 0L : expectedId));
        String mode = p.getString(4);
        check(p.wasNull() == (expectedMode == null));
        check(Objects.equals(mode, expectedMode));
    }

    private static void changes(Connection c, CallableStatement p) throws SQLException {
        try (var s = c.createStatement()) {
            var beforeUpdates = c.setSavepoint("before_updates");
            check(s.executeUpdate("update altora.sites set qty = 2 where id = 3") == 1);
            check(s.executeUpdate("update altora.sites set due = 3 where id = 3") == 1);
            search(p, 5L, 5L, 3L, "позже");
            check(s.executeUpdate("update altora.sites set due = 2 where id = 3") == 1);
            search(p, 5L, 5L, 4L, "сейчас");
            check(s.executeUpdate("update altora.sites set hold = 1 where id = 4") == 1);
            search(p, 5L, 5L, null, "дубль");
            c.rollback(beforeUpdates);
            search(p, 5L, 5L, 3L, "позже");

            var beforeDelete = c.setSavepoint("before_delete");
            check(s.executeUpdate("delete from altora.sites where id = 2") == 1);
            search(p, 5L, 5L, null, "пропуск");
            c.rollback(beforeDelete);
            search(p, 5L, 5L, 3L, "позже");
        }
    }

    private static void stale(CallableStatement p) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("План пережил замену тела пакета");
        } catch (V6Session.ServerError e) {
            if (!"STALE_PACKAGE".equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 4}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("Прежний OUT доступен после ошибки");
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.sites (id number, qty number, hold number, due number)");
            s.execute("create package altora.fulfillment as " + PROCEDURE + "; end;");
            check(s.getWarnings() == null);
            s.execute(BODY.formatted(PROCEDURE, "позже"));
            check(s.getWarnings() == null);
            // Блокировка должна отсечь сложение с переполнением в ELSIF.
            check(s.executeUpdate("insert into altora.sites values (1, 9223372036854775807, 1, 1)") == 1);
            check(s.executeUpdate("insert into altora.sites values (2, 5, null, 0)") == 1);
            check(s.executeUpdate("insert into altora.sites values (3, null, 0, 5)") == 1);
            check(s.executeUpdate("insert into altora.sites values (4, 5, 0, 0)") == 1);
            check(s.executeUpdate("insert into altora.sites values (5, 5, 0, 0)") == 1);
            check(s.executeUpdate("insert into altora.sites values (5, 5, 0, 0)") == 1);
            c.commit();

            try (var p = c.prepareCall(CALL)) {
                register(p);
                search(p, null, 5L, null, null);
                search(p, 0L, 5L, null, null);
                search(p, 5L, null, null, null);
                search(p, 5L, 0L, null, null);
                search(p, 2L, 5L, null, null);
                search(p, 5L, 5L, 3L, "позже");
                changes(c, p);
                s.execute(BODY.formatted(PROCEDURE, "ожидание"));
                check(s.getWarnings() == null);
                stale(p);
            }
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var c = connect(port, 12)) {
            c.setAutoCommit(false);
            if (create) install(c);
            try (var p = c.prepareCall(CALL)) {
                register(p);
                search(p, 5L, 5L, 3L, "ожидание");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-fulfillment");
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
        System.out.println("OK JDBC v12, выбор склада и восстановление пакета");
    }
}
