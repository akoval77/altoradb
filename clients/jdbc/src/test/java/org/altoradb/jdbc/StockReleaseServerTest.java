package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Снятие резерва через UPDATE и DELETE в одном вызове с транзакцией клиента. */
final class StockReleaseServerTest {
    private static final String PLACE = "procedure place(p_request in number, p_id in number, "
            + "p_need in number, p_changed out number, p_free out number, p_status out varchar2(16))";
    private static final String RELEASE = "procedure release_hold(p_request in number, p_id in number, "
            + "p_changed out number, p_free out number, p_status out varchar2(16))";
    static final String SPEC = "create package altora.reserve_api as " + PLACE + "; " + RELEASE + "; end;";
    static final String BODY = """
            create or replace package body altora.reserve_api as
              @place@ as
                v_bin altora.stock_balance%rowtype;
                v_qty number; v_old number; v_new number;
                v_zone altora.stock_hold.zone%type;
                v_count number;
              begin
                p_changed := 0;
                p_free := null;
                if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
                   or p_need is null or p_need <= 0 then
                  p_status := 'ввод';
                else
                  select * into v_bin from altora.stock_balance where id = p_id;
                  if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                     or v_bin.held < 0 or v_bin.held > v_bin.qty then
                    p_status := 'сверка';
                  elsif v_bin.qty - v_bin.held < p_need then
                    p_status := 'мало';
                  elsif v_bin.zone is null then
                    p_status := 'без зоны';
                  else
                    v_qty := v_bin.qty; v_old := v_bin.held; v_zone := v_bin.zone;
                    v_new := v_old + p_need;
                    update altora.stock_balance set held = v_new
                      where id = p_id and qty = v_qty and held = v_old and zone = v_zone;
                    v_count := sql%rowcount;
                    p_changed := v_count;
                    if v_count = 0 then
                      p_status := 'повтор';
                    else
                      insert into altora.stock_hold values (p_request, p_id, p_need, v_zone);
                      p_free := v_qty - v_new;
                      p_status := 'резерв';
                    end if;
                  end if;
                end if;
              exception when no_data_found then p_status := 'пропуск';
              end place;
              @release@ as
                v_bin altora.stock_balance%rowtype;
                v_hold altora.stock_hold%rowtype;
                v_qty number; v_old number; v_new number;
                v_need number; v_zone varchar2(16);
                v_updated number; v_deleted number; ready number := 1;
              begin
                p_changed := 0;
                p_free := null;
                if p_request is null or p_request <= 0 or p_id is null or p_id <= 0 then
                  p_status := 'ввод';
                else
                  begin
                    select * into v_bin from altora.stock_balance where id = p_id;
                  exception when no_data_found then ready := 0; p_status := 'сверка';
                  end;
                  if ready = 1 then
                    begin
                      select * into v_hold from altora.stock_hold where request_id = p_request;
                    exception when no_data_found then ready := 0; p_status := 'нет';
                    end;
                  end if;
                  if ready = 1 then
                    if v_hold.stock_id <> p_id or v_hold.need <= 0 or v_bin.held is null
                       or v_bin.qty is null or v_hold.need > v_bin.held or v_bin.held > v_bin.qty then
                      p_status := 'сверка';
                    else
                      v_need := v_hold.need; v_zone := v_hold.zone;
                      v_qty := v_bin.qty; v_old := v_bin.held;
                      v_new := v_old - v_need;
                      update altora.stock_balance set held = v_new
                        where id = p_id and held = v_old and qty = v_qty and zone = v_zone;
                      v_updated := sql%rowcount;
                      if v_updated = 0 then
                        p_status := 'повтор';
                      else
                        delete from altora.stock_hold
                          where request_id = p_request and stock_id = p_id
                            and need = /* объём */ v_need and zone = v_zone;
                        v_deleted := sql%rowcount;
                        if v_deleted = 0 then raise no_data_found; end if;
                        p_changed := v_deleted;
                        p_free := v_qty - v_new;
                        p_status := 'снято';
                      end if;
                    end if;
                  end if;
                end if;
              end release_hold;
            end reserve_api;
            """.replace("@place@", PLACE).replace("@release@", RELEASE);

    private static final String PLACE_CALL = "begin altora.reserve_api.place(?, ?, ?, ?, ?, ?); end;";
    private static final String RELEASE_CALL = "begin altora.reserve_api.release_hold(?, ?, ?, ?, ?); end;";
    private static final String BAD = BODY.replace("v_need and zone", "v_needd and zone");
    private static final String MISS = BODY.replace("v_need and zone", "p_request and zone");

    private record Hold(long request, long need) {}
    private static final Hold FIRST = new Hold(201, 3);
    private static final Hold SECOND = new Hold(202, 2);

    private static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null,
                "Ожидался успешный DDL без предупреждений");
    }

    private static void row(ResultSet rows, String... expected) throws SQLException {
        check(rows.next() && rows.getMetaData().getColumnCount() == expected.length,
                "Нет ожидаемой строки или неверное число столбцов");
        for (int i = 0; i < expected.length; i++) {
            var value = rows.getString(i + 1);
            check(rows.wasNull() == (expected[i] == null) && Objects.equals(value, expected[i]),
                    "Неверное значение или признак NULL в столбце " + (i + 1));
        }
    }

    private static void source(Statement s, String part, String sql) throws SQLException {
        try (var rows = s.executeQuery("select * from user_source where type='" + part + "' order by line")) {
            int line = 0;
            for (var text : sql.split("(?<=\n)")) {
                row(rows, "ALTORA", "RESERVE_API", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next(), "Лишняя строка USER_SOURCE");
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0, "Ожидалась публикация ошибочного тела");
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null,
                "Ожидалось одно предупреждение 01000");
        int offset = BAD.indexOf("v_needd");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()), "Неверная диагностика опечатки в DELETE");
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "RESERVE_API", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next(), "Лишняя ошибка в USER_ERRORS");
        }
        source(reader, "PACKAGE BODY", BAD);
    }

    private static void arguments(Statement s, String procedure, String... names) throws SQLException {
        try (var rows = s.executeQuery("select * from user_arguments where object_name='"
                + procedure + "' order by position")) {
            for (int i = 0; i < names.length; i++) {
                boolean text = i == names.length - 1;
                row(rows, "ALTORA", "RESERVE_API", procedure, names[i], Integer.toString(i + 1),
                        i < names.length - 3 ? "IN" : "OUT", text ? "VARCHAR2" : "NUMBER", text ? "16" : null);
            }
            check(!rows.next(), "Лишний аргумент " + procedure);
        }
    }

    private static void catalog(Statement s) throws SQLException {
        source(s, "PACKAGE", SPEC);
        source(s, "PACKAGE BODY", BODY);
        try (var rows = s.executeQuery("select * from user_errors")) {
            check(!rows.next(), "Исправленное тело содержит ошибки");
        }
        arguments(s, "PLACE", "P_REQUEST", "P_ID", "P_NEED", "P_CHANGED", "P_FREE", "P_STATUS");
        arguments(s, "RELEASE_HOLD", "P_REQUEST", "P_ID", "P_CHANGED", "P_FREE", "P_STATUS");
    }

    private static void state(Statement s, Hold... expected) throws SQLException {
        long held = 0;
        for (var h : expected) held += h.need();
        try (var rows = s.executeQuery("select * from altora.stock_balance order by id")) {
            row(rows, "1", "7", Long.toString(held), "юг");
            check(!rows.next(), "Лишний остаток");
        }
        try (var rows = s.executeQuery("select * from altora.stock_hold order by request_id")) {
            for (var h : expected) row(rows, Long.toString(h.request()), "1", Long.toString(h.need()), "юг");
            check(!rows.next(), "Лишний резерв");
        }
    }

    private static void register(CallableStatement call, int first) throws SQLException {
        call.registerOutParameter(first, Types.NUMERIC);
        call.registerOutParameter(first + 1, Types.NUMERIC);
        call.registerOutParameter(first + 2, Types.VARCHAR);
    }

    private static void execute(CallableStatement call, int first, Long free, String status) throws SQLException {
        check(!call.execute() && call.getUpdateCount() == -1, "Ожидались только OUT");
        long changed = call.getLong(first);
        check(!call.wasNull() && changed == (free == null ? 0 : 1), "Неверный P_CHANGED");
        long actual = call.getLong(first + 1);
        check(call.wasNull() == (free == null) && actual == (free == null ? 0L : free), "Неверный P_FREE");
        String text = call.getString(first + 2);
        check(!call.wasNull() && status.equals(text), "Неверный P_STATUS, ожидалось " + status);
    }

    private static void place(CallableStatement call, Hold h, long free) throws SQLException {
        call.setLong(1, h.request());
        call.setLong(2, 1);
        call.setLong(3, h.need());
        execute(call, 4, free, "резерв");
    }

    private static void release(CallableStatement call, long request, long free) throws SQLException {
        call.setLong(1, request);
        call.setLong(2, 1);
        execute(call, 3, free, "снято");
    }

    // Временное тело обновляет остаток, но DELETE заведомо не находит строку.
    private static void failedDelete(Connection a, Statement writer, Statement reader) throws SQLException {
        ddl(writer, MISS);
        try (var p = a.prepareCall(PLACE_CALL); var r = a.prepareCall(RELEASE_CALL)) {
            register(p, 4);
            register(r, 3);
            place(p, FIRST, 4);
            var keep = a.setSavepoint("keep_first");
            r.setLong(1, SECOND.request());
            r.setLong(2, 1);
            execute(r, 3, null, "нет");
            r.setLong(1, FIRST.request());
            try {
                r.execute();
                throw new AssertionError("После DELETE без совпадения ожидался NO_DATA_FOUND");
            } catch (V6Session.ServerError e) {
                if (!"NO_DATA_FOUND".equals(e.code())) throw e;
            }
            for (int index = 3; index <= 5; index++) {
                try {
                    if (index == 5) r.getString(index);
                    else r.getLong(index);
                    throw new AssertionError("После NO_DATA_FOUND доступен прежний OUT " + index);
                } catch (SQLException e) {
                    if (!"HY010".equals(e.getSQLState())) throw e;
                }
            }
            // Сначала проверяем собственный откат вызова, затем точку клиента.
            state(writer, FIRST);
            state(reader);
            a.rollback(keep);
            state(writer, FIRST);
        }
        a.rollback();
        state(writer);
    }

    private static void install(Connection a, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock_balance(id number primary key, "
                + "qty number, held number, zone varchar2(16))");
        ddl(writer, "create table altora.stock_hold(request_id number primary key, "
                + "stock_id number not null, need number not null, zone varchar2(16) not null)");
        check(writer.executeUpdate("insert into altora.stock_balance values (1,7,0,'юг')") == 1,
                "Ожидался начальный остаток");
        a.commit();
        ddl(writer, SPEC);
        typo(writer, reader);
        failedDelete(a, writer, reader);
        ddl(writer, BODY);
        catalog(reader);
        try (var p = a.prepareCall(PLACE_CALL)) {
            register(p, 4);
            place(p, FIRST, 4);
            place(p, SECOND, 2);
        }
        state(writer, FIRST, SECOND);
        state(reader);
        a.commit();
        state(reader, FIRST, SECOND);
    }

    private static void create(int port) throws SQLException {
        try (var a = connect(port, 12); var writer = a.createStatement()) {
            a.setAutoCommit(false);
            try (var b = connect(port, 12); var reader = b.createStatement()) {
                b.setAutoCommit(false);
                install(a, writer, reader);
                try (var r = a.prepareCall(RELEASE_CALL)) {
                    register(r, 3);
                    r.setNull(1, Types.NUMERIC);
                    r.setLong(2, 1);
                    execute(r, 3, null, "ввод");
                    r.setLong(1, 201);
                    r.setLong(2, 99);
                    execute(r, 3, null, "сверка");
                    var keep = a.setSavepoint("before_release");
                    release(r, 201, 5);
                    state(writer, SECOND);
                    state(reader, FIRST, SECOND);
                    a.rollback(keep);
                    state(writer, FIRST, SECOND);
                    state(reader, FIRST, SECOND);
                    release(r, 201, 5);
                    a.commit();
                    state(writer, SECOND);
                    state(reader, SECOND);
                }
                try (var r = b.prepareCall(RELEASE_CALL)) {
                    register(r, 3);
                    release(r, 202, 7);
                    state(reader);
                    state(writer, SECOND);
                    b.rollback();
                    state(reader, SECOND);
                    // На том же плане после ненулевого P_FREE получаем SQL NULL.
                    r.setLong(1, 201);
                    execute(r, 3, null, "нет");
                    state(reader, SECOND);
                    release(r, 202, 7);
                    state(reader);
                    state(writer, SECOND);
                }
                // Закрытие B без фиксации должно вернуть резерв 202.
            }
            state(writer, SECOND);
        }
    }

    private static void reopen(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var reader = a.createStatement(); var writer = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            state(reader, SECOND);
            state(writer, SECOND);
            catalog(reader);
            try (var r = b.prepareCall(RELEASE_CALL)) {
                register(r, 3);
                release(r, 202, 7);
                state(writer);
                state(reader, SECOND);
                b.rollback();
                state(writer, SECOND);
                state(reader, SECOND);
            }
        }
    }

    private static ProcessBuilder server(String executable, String mode, String db) {
        return new ProcessBuilder(executable, "--port", "0", mode, db,
                "--allow-package-ddl", "--package-dictionary", "--allow-package-insert",
                "--allow-package-update", "--allow-package-delete");
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-release-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(server(executable, "--create-typed", db), StockReleaseServerTest::create);
            ServerTest.serve(server(executable, "--open-typed", db), StockReleaseServerTest::reopen);
        } finally {
            try (var paths = Files.walk(root)) {
                for (var path : paths.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, снятие резерва, откат и восстановление остатка");
    }
}
