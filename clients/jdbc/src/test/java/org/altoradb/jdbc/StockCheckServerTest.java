package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Первый проблемный остаток, откат исправлений, замена и восстановление тела пакета. */
final class StockCheckServerTest {
    private static final String PROCEDURE = """
            procedure first_issue(p_last in number, p_id out number,
                                  p_note in varchar2(16), p_reason out varchar2(16))""";
    private static final String BODY = """
            create or replace package body altora.stock_check as
              %s as
                v_id number := 1;
                v_qty number;
              begin
                while p_reason is null loop
                  exit when p_last is null;
                  exit when v_id > p_last;
                  select qty into v_qty from altora.stock where id = v_id;
                  if v_qty is null then
                    if p_note is not null then
                      p_reason := p_note;
                    else
                      p_reason := '%s';
                    end if;
                  elsif v_qty < 0 then
                    p_reason := 'минус';
                  elsif v_qty <= 0 then
                    p_reason := 'нет';
                  else
                    v_id := v_id + 1;
                  end if;
                end loop;
                if p_reason is not null then
                  p_id := v_id;
                end if;
              exception
                when no_data_found then
                  p_reason := 'пропуск';
                when too_many_rows then
                  p_reason := 'дубль';
              end;
            end;
            """;
    private static final String CALL = "begin altora.stock_check.first_issue(?, ?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Ошибка проверки остатков через JDBC v12");
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(4, Types.VARCHAR);
    }

    private static void search(CallableStatement p, Long last, String note,
                               Long expectedId, String expectedReason) throws SQLException {
        if (last == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, last);
        if (note == null) p.setNull(3, Types.VARCHAR);
        else p.setString(3, note);
        check(!p.execute());
        long id = p.getLong(2);
        check(p.wasNull() == (expectedId == null));
        check(id == (expectedId == null ? 0L : expectedId));
        String reason = p.getString(4);
        check(p.wasNull() == (expectedReason == null));
        check(Objects.equals(reason, expectedReason));
    }

    private static void changes(Connection c, CallableStatement p) throws SQLException {
        try (var s = c.createStatement()) {
            var beforeFixes = c.setSavepoint("before_fixes");
            check(s.executeUpdate("update altora.stock set qty = 1 where id = 2") == 1);
            search(p, 5L, null, 3L, "минус");
            check(s.executeUpdate("update altora.stock set qty = 2 where id = 3") == 1);
            search(p, 5L, null, 4L, "нет");
            check(s.executeUpdate("update altora.stock set qty = 3 where id = 4") == 1);
            search(p, 4L, null, null, null);
            search(p, 5L, null, null, "дубль");
            c.rollback(beforeFixes);
            search(p, 5L, "уточнить", 2L, "уточнить");

            var beforeDelete = c.setSavepoint("before_delete");
            check(s.executeUpdate("delete from altora.stock where id = 2") == 1);
            search(p, 5L, null, null, "пропуск");
            c.rollback(beforeDelete);
            search(p, 5L, "уточнить", 2L, "уточнить");
        }
    }

    private static void stale(CallableStatement p) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("Старый план остался доступен");
        } catch (V6Session.ServerError e) {
            if (!"STALE_PACKAGE".equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 4}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("Остался доступен прежний OUT " + index);
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void install(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.execute("create table altora.stock (id number, qty number)");
            s.execute("create or replace package altora.stock_check as " + PROCEDURE + "; end;");
            check(s.getWarnings() == null);
            s.execute(BODY.formatted(PROCEDURE, "пересчёт"));
            check(s.getWarnings() == null);
            check(s.executeUpdate("insert into altora.stock values (1, 4)") == 1);
            check(s.executeUpdate("insert into altora.stock values (2, null)") == 1);
            check(s.executeUpdate("insert into altora.stock values (3, -1)") == 1);
            check(s.executeUpdate("insert into altora.stock values (4, 0)") == 1);
            check(s.executeUpdate("insert into altora.stock values (5, 1)") == 1);
            check(s.executeUpdate("insert into altora.stock values (5, 2)") == 1);
            c.commit();

            try (var p = c.prepareCall(CALL)) {
                register(p);
                search(p, null, null, null, null);
                search(p, 0L, null, null, null);
                search(p, 1L, null, null, null);
                search(p, 5L, "уточнить", 2L, "уточнить");
                search(p, 5L, "", 2L, "пересчёт");
                search(p, 5L, null, 2L, "пересчёт");
                changes(c, p);
                s.execute(BODY.formatted(PROCEDURE, "проверка"));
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
                search(p, 5L, null, 2L, "проверка");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-check");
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
        System.out.println("OK JDBC v12, первый проблемный остаток и восстановление пакета");
    }
}
