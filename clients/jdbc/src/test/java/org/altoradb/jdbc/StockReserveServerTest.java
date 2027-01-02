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

/** Условное изменение остатка и вставка резерва в одной транзакции клиента JDBC v12. */
final class StockReserveServerTest {
    private static final String SIGNATURE = "procedure place(p_request in number, p_id in number, "
            + "p_need in number, p_changed out number, p_free out number, p_status out varchar2(16))";
    private static final String SPEC = "create package altora.reserve_api as " + SIGNATURE + "; end;";
    private static final String BODY = """
            create or replace package body altora.reserve_api as
              @signature@ as
                v_bin altora.stock_balance%rowtype;
                v_qty number;
                v_old number;
                v_new number;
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
                    v_qty := v_bin.qty;
                    v_old := v_bin.held;
                    v_zone := v_bin.zone;
                    v_new := v_old + p_need;
                    update altora.stock_balance set held = v_new
                      where id = p_id and qty = v_qty and held = /* прежнее */ v_old and zone = v_zone;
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
              exception
                when no_data_found then p_status := 'пропуск';
              end place;
            end reserve_api;
            """.replace("@signature@", SIGNATURE);
    private static final String BAD = BODY.replace("v_old and zone", "v_oldd and zone");
    private static final String CALL = "begin altora.reserve_api.place(?, ?, ?, ?, ?, ?); end;";

    private record Hold(long request, long need) {}
    private static final Hold FIRST = new Hold(201, 3);
    private static final Hold TEMPORARY = new Hold(202, 4);
    private static final Hold RETRY = new Hold(203, 4);

    private static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null,
                "Ожидался DDL без предупреждений " + sql);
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

    private static void source(Statement s, String part, String sql) throws SQLException {
        try (var rows = s.executeQuery("select * from user_source where type='" + part + "' order by line")) {
            int line = 0;
            for (String text : sql.split("(?<=\n)")) {
                row(rows, "ALTORA", "RESERVE_API", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next(), "Лишняя строка USER_SOURCE для " + part);
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0, "Ожидался DDL с предупреждением");
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null,
                "Ожидалось единственное предупреждение 01000");
        int offset = BAD.indexOf("v_oldd");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()), warning.getMessage());
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "RESERVE_API", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next(), "Лишняя ошибка RESERVE_API");
        }
        source(reader, "PACKAGE BODY", BAD);
    }

    private static void catalog(Statement s) throws SQLException {
        source(s, "PACKAGE", SPEC);
        source(s, "PACKAGE BODY", BODY);
        try (var rows = s.executeQuery("select * from user_errors")) {
            check(!rows.next(), "После исправления тела осталась ошибка");
        }
        try (var rows = s.executeQuery("select * from user_arguments order by position")) {
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_REQUEST", "1", "IN", "NUMBER", null);
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_ID", "2", "IN", "NUMBER", null);
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_NEED", "3", "IN", "NUMBER", null);
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_CHANGED", "4", "OUT", "NUMBER", null);
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_FREE", "5", "OUT", "NUMBER", null);
            row(rows, "ALTORA", "RESERVE_API", "PLACE", "P_STATUS", "6", "OUT", "VARCHAR2", "16");
            check(!rows.next(), "Лишний аргумент PLACE");
        }
    }

    // Каждый раз открываем два новых ResultSet. Все успешные резервы относятся к товару 1.
    private static void state(Statement s, Hold... expected) throws SQLException {
        long held = 0;
        for (var h : expected) held += h.need();
        try (var rows = s.executeQuery("select * from altora.stock_balance order by id")) {
            row(rows, "1", "7", Long.toString(held), "юг");
            row(rows, "2", "5", "5", "юг");
            row(rows, "3", null, "0", "юг");
            row(rows, "4", "7", "0", null);
            check(!rows.next(), "Лишняя строка stock_balance");
        }
        try (var rows = s.executeQuery("select * from altora.stock_hold order by request_id")) {
            for (var h : expected) {
                row(rows, Long.toString(h.request()), "1", Long.toString(h.need()), "юг");
            }
            check(!rows.next(), "Лишний резерв в stock_hold");
        }
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(4, Types.NUMERIC);
        p.registerOutParameter(5, Types.NUMERIC);
        p.registerOutParameter(6, Types.VARCHAR);
    }

    private static void number(CallableStatement p, int index, Long value) throws SQLException {
        if (value == null) p.setNull(index, Types.NUMERIC);
        else p.setLong(index, value);
    }

    private static void place(CallableStatement p, Long request, Long id, Long need,
                              Long expectedFree, String expectedStatus) throws SQLException {
        number(p, 1, request);
        number(p, 2, id);
        number(p, 3, need);
        check(!p.execute() && p.getUpdateCount() == -1, "Ожидались только OUT");
        long changed = p.getLong(4);
        boolean changedNull = p.wasNull();
        long free = p.getLong(5);
        boolean freeNull = p.wasNull();
        String status = p.getString(6);
        boolean statusNull = p.wasNull();
        check(!changedNull && changed == (expectedFree == null ? 0 : 1)
                        && freeNull == (expectedFree == null) && free == (expectedFree == null ? 0L : expectedFree)
                        && !statusNull && expectedStatus.equals(status),
                "PLACE(" + request + ", " + id + ", " + need + ") ожидалось " + expectedStatus
                        + ", p_free=" + expectedFree + ", получено p_changed=" + (changedNull ? null : changed)
                        + ", p_free=" + (freeNull ? null : free) + ", p_status=" + status);
    }

    private static void reserve(CallableStatement p, Hold h, long free) throws SQLException {
        place(p, h.request(), 1L, h.need(), free, "резерв");
    }

    private static void rejected(CallableStatement p) throws SQLException {
        for (Long invalid : new Long[]{null, 0L, -1L}) {
            place(p, invalid, 1L, 1L, null, "ввод");
            place(p, 210L, invalid, 1L, null, "ввод");
            place(p, 211L, 1L, invalid, null, "ввод");
            // До чтения строки с отсутствующим ключом или некорректным количеством.
            place(p, invalid, 5L, 1L, null, "ввод");
            place(p, 212L, 3L, invalid, null, "ввод");
        }
        place(p, 213L, 5L, 1L, null, "пропуск");
        place(p, 214L, 3L, 1L, null, "сверка");
        place(p, 215L, 2L, 1L, null, "мало");
        place(p, 216L, 4L, 8L, null, "мало");
        place(p, 217L, 4L, 1L, null, "без зоны");
        place(p, 218L, 1L, 5L, null, "мало");
    }

    private static void duplicate(CallableStatement p) throws SQLException {
        p.setLong(1, FIRST.request());
        p.setLong(2, 1L);
        p.setLong(3, 1L);
        try {
            p.execute();
            throw new AssertionError("Повтор 201 не отклонён");
        } catch (V6Session.ServerError e) {
            if (!"DUPLICATE_KEY".equals(e.code())) throw e;
        }
        for (int index : new int[]{4, 5, 6}) {
            try {
                if (index == 6) p.getString(index);
                else p.getLong(index);
                throw new AssertionError("После DUPLICATE_KEY остался доступен OUT " + index);
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void invalidStock(Connection a, Statement s, CallableStatement p) throws SQLException {
        var before = a.setSavepoint("before_invalid_stock");
        for (String values : new String[]{"7,2,null,'юг'", "8,-1,0,'юг'", "9,2,-1,'юг'", "10,2,3,'юг'"}) {
            check(s.executeUpdate("insert into altora.stock_balance values (" + values + ")") == 1, values);
        }
        for (long id = 7; id <= 10; id++) place(p, 220L + id, id, 1L, null, "сверка");
        try (var rows = s.executeQuery("select * from altora.stock_hold order by request_id")) {
            row(rows, "201", "1", "3", "юг");
            check(!rows.next(), "Некорректный остаток привёл к вставке резерва");
        }
        a.rollback(before);
        state(s, FIRST);
    }

    private static void install(Connection a, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock_balance(id number primary key, "
                + "qty number, held number, zone varchar2(16))");
        ddl(writer, "create table altora.stock_hold(request_id number primary key, "
                + "stock_id number not null, need number not null, zone varchar2(16) not null)");
        for (String values : new String[]{"1,7,0,'юг'", "2,5,5,'юг'", "3,null,0,'юг'", "4,7,0,null"}) {
            check(writer.executeUpdate("insert into altora.stock_balance values (" + values + ")") == 1, values);
        }
        a.commit();
        ddl(writer, SPEC);
        // Отдельная проверка передачи нулевого SQL%ROWCOUNT через JDBC.
        // Во временном теле намеренно задаём несовпадающее qty без гонки по времени.
        ddl(writer, BODY.replace("v_qty := v_bin.qty;", "v_qty := v_bin.qty + 1;"));
        try (var p = a.prepareCall(CALL)) {
            register(p);
            place(p, 200L, 1L, 3L, null, "повтор");
            state(writer);
        }
        a.rollback();
        typo(writer, reader);
        ddl(writer, BODY);
        catalog(reader);
        state(writer);
        state(reader);
    }

    private static void create(int port) throws SQLException {
        try (var a = connect(port, 12); var writer = a.createStatement()) {
            a.setAutoCommit(false);
            try (var b = connect(port, 12); var reader = b.createStatement()) {
                b.setAutoCommit(false);
                install(a, writer, reader);
                try (var p = a.prepareCall(CALL)) {
                    register(p);
                    reserve(p, FIRST, 4);
                    state(writer, FIRST);
                    state(reader);
                    var afterFirst = a.setSavepoint("after_first");
                    reserve(p, TEMPORARY, 0);
                    state(writer, FIRST, TEMPORARY);
                    state(reader);
                    a.rollback(afterFirst);
                    state(writer, FIRST);
                    // В p остались три успешных OUT предыдущего вызова.
                    duplicate(p);
                    // До какого-либо отката клиентом должны сохраниться обе части только первого резерва.
                    state(writer, FIRST);
                    state(reader);
                    rejected(p);
                    state(writer, FIRST);
                    invalidStock(a, writer, p);
                    reserve(p, TEMPORARY, 0);
                    state(writer, FIRST, TEMPORARY);
                    a.rollback(afterFirst);
                    state(writer, FIRST);
                    state(reader);
                    a.commit();
                    state(reader, FIRST);
                }
                try (var p = b.prepareCall(CALL)) {
                    register(p);
                    reserve(p, RETRY, 0);
                    state(reader, FIRST, RETRY);
                    state(writer, FIRST);
                }
                // Закрываем B без COMMIT и без явного ROLLBACK.
            }
            state(writer, FIRST);
        }
    }

    private static void reopen(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var reader = a.createStatement(); var writer = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            // Сверяем данные до любого вызова. Повторных DDL после открытия нет.
            state(reader, FIRST);
            state(writer, FIRST);
            catalog(reader);
            try (var p = b.prepareCall(CALL)) {
                register(p);
                rejected(p);
                state(writer, FIRST);
                reserve(p, RETRY, 0);
                state(writer, FIRST, RETRY);
                state(reader, FIRST);
                b.rollback();
                state(writer, FIRST);
                state(reader, FIRST);
                duplicate(p);
                state(writer, FIRST);
                state(reader, FIRST);
                b.rollback();
            }
        }
    }

    private static ProcessBuilder server(String executable, String mode, String db) {
        return new ProcessBuilder(executable, "--port", "0", mode, db,
                "--allow-package-ddl", "--package-dictionary", "--allow-package-insert",
                "--allow-package-update");
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-reserve-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(server(executable, "--create-typed", db), StockReserveServerTest::create);
            ServerTest.serve(server(executable, "--open-typed", db), StockReserveServerTest::reopen);
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, резерв товара, ручная фиксация и восстановление остатка");
    }
}
