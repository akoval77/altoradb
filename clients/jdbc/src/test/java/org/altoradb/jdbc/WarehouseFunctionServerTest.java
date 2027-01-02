package org.altoradb.jdbc;

import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Функция пакета в памяти. Результат занимает первый слот JDBC. */
final class WarehouseFunctionServerTest {
    static final String SPEC = """
            create or replace package altora.warehouse as
              function free_qty(p_id in number) return number;
              procedure read_qty(p_id in number, p_qty out number);
            end warehouse;""";
    static final String BODY = """
            create or replace package body altora.warehouse as
              procedure read_qty(p_id in number, p_qty out number) as
              begin
                select qty into p_qty from altora.stock where id = p_id;
              end read_qty;
              function free_qty(p_id in number) return number as
                q number;
                h number;
              begin
                if p_id is null or p_id <= 0 then return null; end if;
                select qty, held into q, h from altora.stock where id = p_id;
                if q is null or h is null or q < 0 or h < 0 or h > q then return null; end if;
                return q - h;
              exception when no_data_found then return null;
              end free_qty;
            end warehouse;""";
    static final String BAD = BODY.replace("select qty, held", "select qty, held_typo");
    static final String CALL = "begin ? := altora.warehouse.free_qty(?); end;";
    private static final String READ = "begin altora.warehouse.read_qty(?,?); end;";
    private static final String CHANGE = "update altora.stock set held=5 where id=1";
    private static final String REPLACEMENT = BODY.replace("return q - h;", "return (q - h);");

    private static void check(boolean ok, String message) {
        if (!ok) throw new AssertionError(message);
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null,
                "Ожидался DDL без предупреждений");
    }

    private static void row(ResultSet rows, String... expected) throws SQLException {
        check(rows.next() && rows.getMetaData().getColumnCount() == expected.length,
                "Нет ожидаемой строки словаря или неверное число полей");
        for (int i = 0; i < expected.length; i++) {
            String value = rows.getString(i + 1);
            check(rows.wasNull() == (expected[i] == null) && Objects.equals(value, expected[i]),
                    "Неверное значение или признак NULL в поле " + (i + 1));
        }
    }

    private static void source(Statement s, String part, String sql) throws SQLException {
        try (var rows = s.executeQuery("select * from user_source where type='" + part + "' order by line")) {
            int line = 0;
            for (String text : sql.split("(?<=\n)")) {
                row(rows, "ALTORA", "WAREHOUSE", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next(), "Лишняя строка USER_SOURCE");
        }
    }

    private static void catalog(Statement s, String body) throws SQLException {
        source(s, "PACKAGE", SPEC);
        source(s, "PACKAGE BODY", body);
        try (var rows = s.executeQuery("select * from user_errors")) {
            if (body.equals(BAD)) row(rows, "ALTORA", "WAREHOUSE", "PACKAGE BODY", "11", "17", "UNKNOWN_NAME");
            check(!rows.next(), "Лишняя ошибка USER_ERRORS");
        }
        try (var rows = s.executeQuery("select * from user_procedures order by procedure_name")) {
            row(rows, "ALTORA", "WAREHOUSE", "FREE_QTY");
            row(rows, "ALTORA", "WAREHOUSE", "READ_QTY");
            check(!rows.next(), "Лишний член WAREHOUSE");
        }
        try (var rows = s.executeQuery("select * from user_arguments where object_name='FREE_QTY' order by position")) {
            row(rows, "ALTORA", "WAREHOUSE", "FREE_QTY", "RETURN", "0", "OUT", "NUMBER", null);
            row(rows, "ALTORA", "WAREHOUSE", "FREE_QTY", "P_ID", "1", "IN", "NUMBER", null);
            check(!rows.next(), "Лишний аргумент функции");
        }
        try (var rows = s.executeQuery("select * from user_arguments where object_name='READ_QTY' order by position")) {
            row(rows, "ALTORA", "WAREHOUSE", "READ_QTY", "P_ID", "1", "IN", "NUMBER", null);
            row(rows, "ALTORA", "WAREHOUSE", "READ_QTY", "P_QTY", "2", "OUT", "NUMBER", null);
            check(!rows.next(), "Лишний аргумент процедуры");
        }
    }

    private static void install(Connection a, Connection b, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))");
        // Дубли неположительных ключей выявят чтение до проверки входа.
        for (String values : new String[]{
                "1,7,2,'юг'", "2,8,8,'север'", "3,null,0,'юг'", "4,4294967296,0,'юг'",
                "5,7,null,'юг'", "6,-1,0,'юг'", "7,8,-1,'юг'", "8,8,9,'юг'",
                "0,7,2,'юг'", "0,9,3,'юг'", "-1,7,2,'юг'", "-1,9,3,'юг'"}) {
            check(writer.executeUpdate("insert into altora.stock values (" + values + ")") == 1,
                    "Не удалось загрузить остаток");
        }
        a.commit();
        ddl(writer, SPEC);
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0, "Ожидалась публикация ошибочного тела");
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null,
                "Ожидалось одно предупреждение 01000");
        check("PACKAGE BODY INVALID UNKNOWN_NAME (строка 11, столбец 17)".equals(warning.getMessage()),
                "Неверное место ошибки в SELECT INTO");
        catalog(reader, BAD);
        try {
            b.prepareCall(CALL).close();
            throw new AssertionError("Вызов с ошибочным телом подготовлен");
        } catch (V6Session.ServerError e) {
            if (!"INVALID_PACKAGE".equals(e.code())) throw e;
        }
        ddl(writer, BODY);
        catalog(reader, BODY);
    }

    private static void free(CallableStatement p, Long id, Long expected) throws SQLException {
        if (id == null) p.setNull(2, Types.NUMERIC);
        else p.setLong(2, id);
        check(!p.execute(), "У вызова функции появился ResultSet");
        long value = p.getLong(1);
        boolean missing = p.wasNull();
        check(missing == (expected == null) && value == (expected == null ? 0L : expected),
                "Неверный остаток или признак NULL");
    }

    private static void failure(CallableStatement p, String code) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("Ожидалась ошибка " + code);
        } catch (V6Session.ServerError e) {
            if (!code.equals(e.code())) throw e;
        }
        try {
            p.getLong(1);
            throw new AssertionError("Прежний результат доступен после " + code);
        } catch (SQLException e) {
            if (!"HY010".equals(e.getSQLState())) throw e;
        }
    }

    private static void visibility(Connection a, Statement writer, CallableStatement first,
                                   CallableStatement second) throws SQLException {
        free(first, 1L, 5L);
        free(second, 1L, 5L);
        check(writer.executeUpdate(CHANGE) == 1, "Изменение held перед откатом");
        free(first, 1L, 2L);
        free(second, 1L, 5L);
        a.rollback();
        free(first, 1L, 5L);
        free(second, 1L, 5L);
        check(writer.executeUpdate(CHANGE) == 1, "Изменение held перед фиксацией");
        free(first, 1L, 2L);
        free(second, 1L, 5L);
        a.commit();
        free(first, 1L, 2L);
        free(second, 1L, 2L);

        // На том же плане вход 1 остаётся привязанным после успешного вызова.
        check(writer.executeUpdate("insert into altora.stock values (1,19,1,'север')") == 1,
                "Не удалось добавить дубль");
        failure(first, "TOO_MANY_ROWS");
        free(second, 1L, 2L);
        a.rollback();
        free(first, 1L, 2L);
    }

    private static void scenario(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var writer = a.createStatement(); var reader = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            install(a, b, writer, reader);
            try (var read = a.prepareCall(READ)) {
                read.registerOutParameter(2, Types.NUMERIC);
                read.setLong(1, 1);
                check(!read.execute() && read.getLong(2) == 7 && !read.wasNull(),
                        "Нарушен прежний порядок IN и OUT процедуры");
            }
            try (var first = a.prepareCall(CALL); var second = b.prepareCall(CALL)) {
                first.registerOutParameter(1, Types.NUMERIC);
                second.registerOutParameter(1, Types.NUMERIC);
                free(first, 1L, 5L);
                free(first, 2L, 0L);
                free(first, 3L, null);
                free(first, 4L, 4294967296L);
                free(first, null, null);
                for (long id : new long[]{0, -1, 5, 6, 7, 8, 99}) free(first, id, null);
                visibility(a, writer, first, second);
                ddl(writer, REPLACEMENT);
                failure(first, "STALE_PACKAGE");
                failure(second, "STALE_PACKAGE");
            }
            catalog(reader, REPLACEMENT);
            try (var fresh = b.prepareCall("begin ? := warehouse.free_qty(?); end;")) {
                fresh.registerOutParameter(1, Types.NUMERIC);
                free(fresh, 1L, 2L);
            }
        }
    }

    static void run(String executable) throws Exception {
        ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--typed-memory",
                "--allow-package-ddl", "--package-dictionary"), WarehouseFunctionServerTest::scenario);
        System.out.println("OK JDBC v12, warehouse.free_qty, видимость остатка и смена поколения");
    }
}
