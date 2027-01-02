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

/** Заявка на отбор остаётся в транзакции клиента и не меняет остаток. */
final class PickRequestServerTest {
    private static final String SIGNATURE = "procedure submit(p_request in number, p_id in number, "
            + "p_need in number, p_status out varchar2(16))";
    private static final String SPEC = "create package altora.pick_api as " + SIGNATURE + "; end;";
    private static final String BODY = """
            create or replace package body altora.pick_api as
              @signature@ as
                v_bin altora.stock%ROWTYPE;
                v_zone altora.pick_request.zone%TYPE;
              begin
                if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
                   or p_need is null or p_need <= 0 then
                  p_status := 'ввод';
                else
                  select * into v_bin from altora.stock where id = p_id;
                  if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                     or v_bin.held < 0 or v_bin.held > v_bin.qty then
                    p_status := 'сверка';
                  elsif v_bin.qty - v_bin.held < p_need then
                    p_status := 'мало';
                  elsif v_bin.zone is null then
                    p_status := 'без зоны';
                  else
                    v_zone := v_bin.zone;
                    insert into altora.pick_request values (p_request, p_id, p_need, v_zone);
                    p_status := 'очередь';
                  end if;
                end if;
              exception
                when no_data_found then p_status := 'пропуск';
                when too_many_rows then p_status := 'дубль';
              end submit;
            end pick_api;
            """.replace("@signature@", SIGNATURE);
    private static final String BAD = BODY.replace("v_zone);", "v_zon);");
    private static final String CALL = "begin altora.pick_api.submit(?, ?, ?, ?); end;";

    private record Request(long id, long need) {}
    private static final Request FIRST = new Request(101, 5);
    private static final Request TEMPORARY = new Request(108, 1);
    private static final Request RETRY = new Request(109, 4);

    private static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null,
                "Не удалось выполнить без предупреждений " + sql);
    }

    private static void row(ResultSet rows, String... expected) throws SQLException {
        check(rows.next() && rows.getMetaData().getColumnCount() == expected.length,
                "Нет ожидаемой строки или неверное число столбцов");
        for (int i = 0; i < expected.length; i++) {
            String value = rows.getString(i + 1);
            check(rows.wasNull() == (expected[i] == null) && Objects.equals(value, expected[i]),
                    "Столбец " + (i + 1) + ", ожидалось " + expected[i] + ", получено " + value);
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0, "Ожидался DDL с предупреждением");
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null,
                "Ожидалось единственное предупреждение 01000");
        int offset = BAD.indexOf("v_zon);");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()), warning.getMessage());
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "PICK_API", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next(), "Лишняя ошибка тела PICK_API");
        }
    }

    private static void catalog(Statement s) throws SQLException {
        try (var rows = s.executeQuery("select * from user_errors")) {
            check(!rows.next(), "После исправления тела осталась ошибка");
        }
        try (var rows = s.executeQuery("select * from user_arguments order by position")) {
            row(rows, "ALTORA", "PICK_API", "SUBMIT", "P_REQUEST", "1", "IN", "NUMBER", null);
            row(rows, "ALTORA", "PICK_API", "SUBMIT", "P_ID", "2", "IN", "NUMBER", null);
            row(rows, "ALTORA", "PICK_API", "SUBMIT", "P_NEED", "3", "IN", "NUMBER", null);
            row(rows, "ALTORA", "PICK_API", "SUBMIT", "P_STATUS", "4", "OUT", "VARCHAR2", "16");
            check(!rows.next(), "Лишний аргумент SUBMIT");
        }
    }

    private static void originalStock(Statement s) throws SQLException {
        try (var rows = s.executeQuery("select * from altora.stock where id < 6 order by id")) {
            row(rows, "1", "7", "2", "юг");
            row(rows, "2", "5", "5", "юг");
            row(rows, "3", null, "0", "юг");
            row(rows, "4", "7", "0", null);
            check(!rows.next(), "Лишняя строка stock с id < 6");
        }
        try (var rows = s.executeQuery("select * from altora.stock where id >= 6 order by qty")) {
            row(rows, "6", "2", "0", "юг");
            row(rows, "6", "3", "0", "север");
            check(!rows.next(), "Лишняя строка stock с id >= 6");
        }
    }

    private static void queue(Statement s, Request... expected) throws SQLException {
        try (var rows = s.executeQuery("select * from altora.pick_request order by request_id")) {
            for (var request : expected) {
                row(rows, Long.toString(request.id()), "1", Long.toString(request.need()), "юг");
            }
            check(!rows.next(), "В очереди есть лишняя заявка");
        }
    }

    private static void install(Connection a, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))");
        ddl(writer, "create table altora.pick_request(request_id number primary key, "
                + "stock_id number not null, need number not null, zone varchar2(16) not null)");
        for (String values : new String[]{"1,7,2,'юг'", "2,5,5,'юг'", "3,null,0,'юг'",
                "4,7,0,null", "6,2,0,'юг'", "6,3,0,'север'"}) {
            check(writer.executeUpdate("insert into altora.stock values (" + values + ")") == 1, values);
        }
        a.commit();
        ddl(writer, SPEC);
        typo(writer, reader);
        ddl(writer, BODY);
        catalog(reader);
        originalStock(reader);
        queue(writer);
        queue(reader);
    }

    private static void number(CallableStatement p, int index, Long value) throws SQLException {
        if (value == null) p.setNull(index, Types.NUMERIC);
        else p.setLong(index, value);
    }

    private static void submit(CallableStatement p, Long request, Long id, Long need, String expected)
            throws SQLException {
        number(p, 1, request);
        number(p, 2, id);
        number(p, 3, need);
        check(!p.execute() && p.getUpdateCount() == -1, "Ожидался только OUT");
        String status = p.getString(4);
        check(!p.wasNull() && expected.equals(status),
                "submit(" + request + ", " + id + ", " + need + ") ожидалось " + expected + ", получено " + status);
    }

    private static void submit(CallableStatement p, Request request) throws SQLException {
        submit(p, request.id(), 1L, request.need(), "очередь");
    }

    private static void rejected(Connection a, Statement s, CallableStatement p) throws SQLException {
        submit(p, 102L, 1L, 6L, "мало");
        submit(p, 103L, 2L, 1L, "мало");
        submit(p, 104L, 3L, 1L, "сверка");
        submit(p, 105L, 4L, 1L, "без зоны");
        submit(p, 106L, 5L, 1L, "пропуск");
        submit(p, 107L, 6L, 1L, "дубль");
        submit(p, 110L, 4L, 8L, "мало");
        for (Long invalid : new Long[]{null, 0L, -1L}) {
            submit(p, invalid, 1L, 1L, "ввод");
            submit(p, 111L, invalid, 1L, "ввод");
            submit(p, 112L, 1L, invalid, "ввод");
            // Эти два поиска дали бы «пропуск» и «дубль», если бы выполнялись до проверки входа.
            submit(p, invalid, 5L, 1L, "ввод");
            submit(p, 113L, 6L, invalid, "ввод");
        }
        queue(s, FIRST);
        var before = a.setSavepoint("before_invalid_stock");
        for (String values : new String[]{"7,2,null,'юг'", "8,-1,0,'юг'", "9,2,-1,'юг'", "10,2,3,'юг'"}) {
            check(s.executeUpdate("insert into altora.stock values (" + values + ")") == 1, values);
        }
        for (long id = 7; id <= 10; id++) submit(p, 110L + id, id, 1L, "сверка");
        queue(s, FIRST);
        a.rollback(before);
    }

    private static void duplicate(CallableStatement p) throws SQLException {
        number(p, 1, FIRST.id());
        number(p, 2, 1L);
        number(p, 3, FIRST.need());
        try {
            p.execute();
            throw new AssertionError("Повтор заявки 101 не отклонён");
        } catch (V6Session.ServerError e) {
            if (!"DUPLICATE_KEY".equals(e.code())) throw e;
        }
        try {
            p.getString(4);
            throw new AssertionError("После DUPLICATE_KEY доступен прежний OUT");
        } catch (SQLException e) {
            if (!"HY010".equals(e.getSQLState())) throw e;
        }
    }

    private static void create(int port) throws SQLException {
        try (var a = connect(port, 12); var writer = a.createStatement()) {
            a.setAutoCommit(false);
            try (var b = connect(port, 12); var reader = b.createStatement()) {
                b.setAutoCommit(false);
                install(a, writer, reader);
                try (var p = a.prepareCall(CALL)) {
                    p.registerOutParameter(4, Types.VARCHAR);
                    submit(p, FIRST);
                    queue(writer, FIRST);
                    queue(reader);
                    var afterFirst = a.setSavepoint("after_first");
                    submit(p, TEMPORARY);
                    queue(writer, FIRST, TEMPORARY);
                    a.rollback(afterFirst);
                    queue(writer, FIRST);
                    rejected(a, writer, p);
                    duplicate(p);
                    // Сразу после ошибки, пока клиент не откатывал транзакцию.
                    queue(writer, FIRST);
                    queue(reader);
                    originalStock(writer);
                    submit(p, TEMPORARY);
                    // После статуса «очередь» ошибка тоже должна очистить OUT и сохранить обе строки.
                    duplicate(p);
                    queue(writer, FIRST, TEMPORARY);
                    queue(reader);
                    a.rollback(afterFirst);
                    queue(writer, FIRST);
                    queue(reader);
                    a.commit();
                    queue(reader, FIRST);
                    originalStock(reader);
                }
                try (var p = b.prepareCall(CALL)) {
                    p.registerOutParameter(4, Types.VARCHAR);
                    submit(p, RETRY);
                    queue(reader, FIRST, RETRY);
                    queue(writer, FIRST);
                }
                // Закрытие B должно отменить 109 без явного ROLLBACK.
            }
            queue(writer, FIRST);
        }
    }

    private static void reopen(int port) throws SQLException {
        try (var a = connect(port, 12); var s = a.createStatement()) {
            a.setAutoCommit(false);
            catalog(s);
            queue(s, FIRST);
            originalStock(s);
            try (var p = a.prepareCall(CALL)) {
                p.registerOutParameter(4, Types.VARCHAR);
                submit(p, RETRY);
                queue(s, FIRST, RETRY);
                a.rollback();
                queue(s, FIRST);
                originalStock(s);
            }
        }
    }

    private static ProcessBuilder server(String executable, String mode, String db) {
        return new ProcessBuilder(executable, "--port", "0", mode, db,
                "--allow-package-ddl", "--package-dictionary", "--allow-package-insert");
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-pick-request-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(server(executable, "--create-typed", db), PickRequestServerTest::create);
            ServerTest.serve(server(executable, "--open-typed", db), PickRequestServerTest::reopen);
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, регистрация заявок, ручная фиксация и восстановление очереди");
    }
}
