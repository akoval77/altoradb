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

/** Повтор заявки сохраняет исходную зону и не создаёт вторую строку. */
final class PickRetryServerTest {
    // Прямая реализация submit_sql::package(false). CRLF и комментарий перед
    // опечаткой проверяют сохранность исходника и координаты в символах.
    private static final String SPEC = """
            create package altora.pick_api as procedure submit(p_request in number, p_id in number,
                                   p_need in number, p_status out varchar2(16)); procedure submit_once(p_request in number, p_id in number,
                                   p_need in number, p_status out varchar2(16)); end;""";
    private static final String BODY = """
            create or replace package body altora.pick_api as
                     procedure submit(p_request in number, p_id in number,
                                   p_need in number, p_status out varchar2(16)) as\s
                v_bin altora.stock%rowtype;
                v_zone altora.pick_request.zone%type;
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
                     procedure submit_once(p_request in number, p_id in number,
                                   p_need in number, p_status out varchar2(16)) as\s
                v_old altora.pick_request%rowtype;
                v_bin altora.stock%rowtype;
                v_zone altora.pick_request.zone%type;
                v_found number := 1;
                v_stock number := 1;
                v_missing number := 0;
              begin
                if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
                   or p_need is null or p_need <= 0 then
                  p_status := 'ввод';
                else
                  begin
                    select * into v_old from altora.pick_request where request_id = p_request;
                  exception when no_data_found then v_found := 0;
                  end;
                  if v_found = 1 then
                    if v_old.stock_id = p_id and v_old.need = p_need then
                      p_status := 'повтор';
                    else
                      raise dup_val_on_index;
                    end if;
                  else
                    begin
                      select * into v_bin from altora.stock where id = p_id;
                    exception
                      when no_data_found then v_stock := 0;
                      when too_many_rows then v_stock := 2;
                    end;
                    if v_stock = 0 then
                      p_status := 'пропуск';
                    elsif v_stock = 2 then
                      p_status := 'дубль';
                    elsif v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                          or v_bin.held < 0 or v_bin.held > v_bin.qty then
                      p_status := 'сверка';
                    elsif v_bin.qty - v_bin.held < p_need then
                      p_status := 'мало';
                    elsif v_bin.zone is null then
                      p_status := 'без зоны';
                    else
                      v_zone := v_bin.zone;
                      begin
                        insert into altora.pick_request values (p_request, p_id, p_need, v_zone);
                        p_status := 'очередь';
                      exception when dup_val_on_index then
                        begin
                          select * into v_old from altora.pick_request where request_id = p_request;
                        exception when no_data_found then /* ёж */ v_missing := 1;
                        end;
                        if v_missing = 1 then
                          raise;
                        elsif v_old.stock_id = p_id and v_old.need = p_need then
                          p_status := 'повтор';
                        else
                          raise;
                        end if;
                      end;
                    end if;
                  end if;
                end if;
                     end submit_once;
                     end pick_api;""".replace("\n", "\r\n");
    private static final String BAD = BODY.replace("/* ёж */ v_missing := 1", "/* ёж */ v_misssing := 1");
    private static final String SUBMIT = "begin altora.pick_api.submit(?, ?, ?, ?); end;";
    private static final String ONCE = "begin altora.pick_api.submit_once(?, ?, ?, ?); end;";

    private record Request(long request, long id, long need, String zone) {}
    private static final Request FIRST = new Request(101, 1, 5, "юг");
    private static final Request SECOND = new Request(102, 2, 8, "север");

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
                row(rows, "ALTORA", "PICK_API", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next(), "Лишняя строка USER_SOURCE");
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0, "Ожидалась публикация ошибочного тела");
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null,
                "Ожидалось одно предупреждение 01000");
        int offset = BAD.indexOf("v_misssing");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()), "Неверная диагностика в обработчике дубликата");
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "PICK_API", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next(), "Лишняя ошибка в USER_ERRORS");
        }
        source(reader, "PACKAGE BODY", BAD);
    }

    private static void catalog(Statement s) throws SQLException {
        source(s, "PACKAGE", SPEC);
        source(s, "PACKAGE BODY", BODY);
        try (var rows = s.executeQuery("select * from user_errors")) {
            check(!rows.next(), "Исправленное тело содержит ошибки");
        }
        for (String name : new String[]{"SUBMIT", "SUBMIT_ONCE"}) {
            try (var rows = s.executeQuery("select * from user_arguments where object_name='"
                    + name + "' order by position")) {
                row(rows, "ALTORA", "PICK_API", name, "P_REQUEST", "1", "IN", "NUMBER", null);
                row(rows, "ALTORA", "PICK_API", name, "P_ID", "2", "IN", "NUMBER", null);
                row(rows, "ALTORA", "PICK_API", name, "P_NEED", "3", "IN", "NUMBER", null);
                row(rows, "ALTORA", "PICK_API", name, "P_STATUS", "4", "OUT", "VARCHAR2", "16");
                check(!rows.next(), "Лишний аргумент процедуры");
            }
        }
    }

    // Каждый вызов открывает новые результаты в текущей транзакции.
    private static void queue(Statement s, Request... requests) throws SQLException {
        try (var rows = s.executeQuery("select * from altora.pick_request order by request_id")) {
            for (var q : requests) {
                row(rows, Long.toString(q.request()), Long.toString(q.id()), Long.toString(q.need()), q.zone());
            }
            check(!rows.next(), "Лишняя заявка в очереди");
        }
    }

    private static void stock(Statement s, String held, String zone) throws SQLException {
        try (var rows = s.executeQuery("select * from altora.stock order by id")) {
            row(rows, "1", "7", held, zone);
            row(rows, "2", "8", "0", "север");
            check(!rows.next(), "Лишняя строка остатка");
        }
    }

    private static void install(Connection a, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))");
        ddl(writer, "create table altora.pick_request(request_id number primary key, "
                + "stock_id number not null, need number not null, zone varchar2(16) not null)");
        check(writer.executeUpdate("insert into altora.stock values (1,7,2,'юг')") == 1, "Нет первого товара");
        check(writer.executeUpdate("insert into altora.stock values (2,8,0,'север')") == 1, "Нет второго товара");
        a.commit();
        ddl(writer, SPEC);
        typo(writer, reader);
        ddl(writer, BODY);
        catalog(reader);
        stock(reader, "2", "юг");
        queue(reader);
    }

    private static void submit(CallableStatement p, Request q, String expected) throws SQLException {
        p.setLong(1, q.request());
        p.setLong(2, q.id());
        p.setLong(3, q.need());
        status(p, expected);
    }

    private static void status(CallableStatement p, String expected) throws SQLException {
        check(!p.execute() && p.getUpdateCount() == -1, "Ожидался только OUT");
        check(expected.equals(p.getString(4)) && !p.wasNull(), "Неверный статус заявки");
    }

    private static void conflict(CallableStatement p, long id, long need) throws SQLException {
        p.setLong(1, FIRST.request());
        p.setLong(2, id);
        p.setLong(3, need);
        try {
            p.execute();
            throw new AssertionError("Ожидался конфликт номера");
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

    private static void retryAfterConflicts(CallableStatement p, Statement writer) throws SQLException {
        submit(p, FIRST, "повтор");
        conflict(p, 1, 4);
        queue(writer, FIRST);
        submit(p, FIRST, "повтор");
        conflict(p, 2, 5);
        queue(writer, FIRST);
        submit(p, FIRST, "повтор");
    }

    private static void changedStock(Connection b, Statement reader, CallableStatement p) throws SQLException {
        var before = b.setSavepoint("before_stock");
        check(reader.executeUpdate("update altora.stock set zone='запад' where id=1") == 1,
                "Не изменилась зона");
        check(reader.executeUpdate("update altora.stock set held=7 where id=1") == 1,
                "Не изменился остаток");
        submit(p, FIRST, "повтор");
        // Меняем только номер. Для товара 1 и количества 5 свободного остатка уже нет.
        p.setLong(1, SECOND.request());
        status(p, "мало");
        stock(reader, "7", "запад");
        queue(reader, FIRST);
        b.rollback(before);
        stock(reader, "2", "юг");
        queue(reader, FIRST);
    }

    private static void create(int port) throws SQLException {
        try (var a = connect(port, 12); var writer = a.createStatement()) {
            a.setAutoCommit(false);
            try (var b = connect(port, 12); var reader = b.createStatement()) {
                b.setAutoCommit(false);
                install(a, writer, reader);
                try (var p = a.prepareCall(ONCE)) {
                    p.registerOutParameter(4, Types.VARCHAR);
                    submit(p, FIRST, "очередь");
                    var keep = a.setSavepoint("after_first");
                    submit(p, FIRST, "повтор");
                    submit(p, SECOND, "очередь");
                    queue(writer, FIRST, SECOND);
                    queue(reader);
                    a.rollback(keep);
                    queue(writer, FIRST);
                    queue(reader);
                    retryAfterConflicts(p, writer);
                    p.setNull(3, Types.NUMERIC);
                    status(p, "ввод");
                    // Прежний submit сохраняет ошибку даже при полном совпадении.
                    try (var original = a.prepareCall(SUBMIT)) {
                        original.registerOutParameter(4, Types.VARCHAR);
                        submit(original, SECOND, "очередь");
                        conflict(original, 1, 5);
                        queue(writer, FIRST, SECOND);
                        submit(p, SECOND, "повтор");
                    }
                    queue(reader);
                    a.rollback(keep);
                    queue(writer, FIRST);
                    stock(writer, "2", "юг");
                    queue(reader);
                    a.commit();
                    queue(reader, FIRST);
                    stock(reader, "2", "юг");
                }
                try (var p = b.prepareCall(ONCE)) {
                    p.registerOutParameter(4, Types.VARCHAR);
                    submit(p, FIRST, "повтор");
                    changedStock(b, reader, p);
                    submit(p, SECOND, "очередь");
                    queue(reader, FIRST, SECOND);
                    queue(writer, FIRST);
                }
                // Закрываем B без фиксации второй заявки.
            }
            queue(writer, FIRST);
            // Проверяем освобождение номера ещё до перезапуска сервера.
            try (var p = a.prepareCall(ONCE)) {
                p.registerOutParameter(4, Types.VARCHAR);
                submit(p, SECOND, "очередь");
                queue(writer, FIRST, SECOND);
                a.rollback();
                queue(writer, FIRST);
            }
            stock(writer, "2", "юг");
        }
    }

    private static void reopen(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var writer = a.createStatement(); var reader = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            queue(writer, FIRST);
            queue(reader, FIRST);
            stock(reader, "2", "юг");
            catalog(reader);
            try (var p = a.prepareCall(ONCE)) {
                p.registerOutParameter(4, Types.VARCHAR);
                retryAfterConflicts(p, writer);
                submit(p, SECOND, "очередь");
                queue(writer, FIRST, SECOND);
                queue(reader, FIRST);
                a.rollback();
                queue(writer, FIRST);
                queue(reader, FIRST);
                stock(writer, "2", "юг");
            }
        }
    }

    private static ProcessBuilder server(String executable, String mode, String db) {
        return new ProcessBuilder(executable, "--port", "0", mode, db,
                "--allow-package-ddl", "--package-dictionary", "--allow-package-insert");
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-pick-retry-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(server(executable, "--create-typed", db), PickRetryServerTest::create);
            ServerTest.serve(server(executable, "--open-typed", db), PickRetryServerTest::reopen);
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, повторная подача заявки, конфликт номера и восстановление очереди");
    }
}
