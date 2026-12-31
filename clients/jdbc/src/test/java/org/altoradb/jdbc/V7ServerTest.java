package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSetMetaData;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Objects;
import java.util.Properties;

import static java.sql.ResultSetMetaData.*;

/** Сквозная проверка JDBC с H7 и соседним соединением H6 на одном сервере. */
final class V7ServerTest {
    private static final String DECIMAL = "cast(-12.305 as number(5,2))";
    private static final String DATE = "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";
    private static final LocalDateTime LEAP = LocalDateTime.of(2024, 2, 29, 23, 59, 59);
    private static final String MIXED = "select " + DECIMAL + " as d, " + DATE + " as t, "
            + "cast(null as number(5,2)) as x, cast(null as date) as y, 7 as n, "
            + "cast(? as varchar2(4)) as v, cast(9223372036854775808 as number(19,0)) as b from dual";

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Неожиданный результат JDBC v7");
    }

    private static void field(ResultSetMetaData md, int i, String name, int type, String typeName,
                              Class<?> javaType, int precision, int scale, int nullable) throws SQLException {
        check(name.equals(md.getColumnName(i)) && name.equals(md.getColumnLabel(i)));
        check(md.getColumnType(i) == type && md.getColumnTypeName(i).equals(typeName));
        check(md.getColumnClassName(i).equals(javaType.getName()));
        check(md.getPrecision(i) == precision && md.getScale(i) == scale && md.isNullable(i) == nullable);
    }

    private static void description(ResultSetMetaData md) throws SQLException {
        check(md.getColumnCount() == 7);
        field(md, 1, "D", Types.NUMERIC, "NUMBER", BigDecimal.class, 5, 2, columnNoNulls);
        field(md, 2, "T", Types.TIMESTAMP, "DATE", LocalDateTime.class, 19, 0, columnNoNulls);
        field(md, 3, "X", Types.NUMERIC, "NUMBER", BigDecimal.class, 5, 2, columnNullable);
        field(md, 4, "Y", Types.TIMESTAMP, "DATE", LocalDateTime.class, 19, 0, columnNullable);
        field(md, 5, "N", Types.NUMERIC, "NUMBER", BigDecimal.class, 19, 0, columnNullableUnknown);
        field(md, 6, "V", Types.VARCHAR, "VARCHAR2", String.class, 4, 0, columnNullableUnknown);
        field(md, 7, "B", Types.NUMERIC, "NUMBER", BigDecimal.class, 19, 0, columnNoNulls);
    }

    private static void rejected(Connection c, String expression, String code) throws SQLException {
        try {
            c.prepareStatement("select " + expression + " as d from dual").close();
            throw new AssertionError("При подготовке ожидалась ошибка " + code);
        } catch (V6Session.ServerError expected) {
            check(expected.code().equals(code));
        }
    }

    private static void mixed(Connection c, Connection legacy) throws SQLException {
        rejected(legacy, DECIMAL, "SYNTAX");
        try (var other = legacy.createStatement();
             var old = other.executeQuery("select 42 as n from dual");
             var neighbor = c.createStatement();
             var pending = neighbor.executeQuery("select " + DATE + " as t from dual");
             var query = c.prepareStatement(MIXED)) {
            description(query.getMetaData());
            for (String value : new String[]{null, "ёж"}) {
                if (value == null) query.setNull(1, Types.VARCHAR);
                else query.setString(1, value);
                try (var rs = query.executeQuery()) {
                    description(rs.getMetaData());
                    check(rs.next());
                    check(rs.getBigDecimal(3) == null && rs.wasNull());
                    check(rs.getLong("x") == 0 && rs.wasNull());
                    check(rs.getObject("y", LocalDateTime.class) == null && rs.wasNull());
                    check(LEAP.equals(rs.getObject(2)) && !rs.wasNull());
                    check(LEAP.equals(rs.getObject("t", LocalDateTime.class)));
                    check(rs.getString("T").equals("2024-02-29 23:59:59"));
                    check(rs.getObject(1).equals(new BigDecimal("-12.31")));
                    check(rs.getObject("n").equals(new BigDecimal("7")));
                    check(Objects.equals(value, rs.getString("v")) && rs.wasNull() == (value == null));
                    for (int index : new int[]{1, 7}) {
                        try {
                            rs.getLong(index);
                            throw new AssertionError("Потеря точности NUMBER при приведении к long");
                        } catch (SQLDataException expected) {
                            check("22003".equals(expected.getSQLState()));
                        }
                    }
                    check(rs.getBigDecimal("D").equals(new BigDecimal("-12.31")));
                    check(rs.getString(7).equals("9223372036854775808") && !rs.wasNull());
                    check(!rs.next());
                }
                description(query.getMetaData());
            }
            rejected(c, DATE.replace("2024", "1900"), "INVALID_DATE");
            rejected(c, "cast(999.995 as number(5,2))", "NUMERIC_OVERFLOW");
            check(pending.next() && LEAP.equals(pending.getObject(1)) && !pending.next());
            check(old.next() && old.getInt(1) == 42 && !old.next());
        }
    }

    private static void boundaries(Connection c) throws SQLException {
        String tiny = "0." + "0".repeat(37) + "1";
        String sql = "select cast(127 as number(5,2)) as b, cast(0 as number(2,2)) as z, "
                + "cast(" + tiny + " as number(38,38)) as n, "
                + DATE.replace("2024-02-29 23:59:59", "0001-01-01 00:00:00") + " as a, "
                + DATE.replace("2024-02-29", "9999-12-31") + " as t from dual";
        try (var s = c.createStatement(); var rs = s.executeQuery(sql)) {
            check(rs.next() && rs.getByte(1) == 127 && rs.getString(1).equals("127.00"));
            check(rs.getString(2).equals("0.00") && rs.getBigDecimal(2).equals(new BigDecimal("0.00")));
            check(rs.getBigDecimal(3).equals(new BigDecimal(tiny)) && tiny.equals(rs.getString(3)));
            check(rs.getObject(4).equals(LocalDateTime.of(1, 1, 1, 0, 0)));
            check(rs.getString(4).equals("0001-01-01 00:00:00"));
            check(rs.getString(5).equals("9999-12-31 23:59:59") && !rs.next());
        }
    }

    private static void wide(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            s.setFetchSize(1024);
            String sql = "select " + (DECIMAL + " as d, ").repeat(31) + DECIMAL + " as d from dual";
            try (var rs = s.executeQuery(sql)) {
                check(rs.next() && rs.findColumn("D") == 1 && rs.getMetaData().getColumnCount() == 32);
                for (int i = 1; i <= 32; i++) check(rs.getString(i).equals("-12.31"));
                check(!rs.next());
            }
        }
        // Оценка порции по всем 32 дескрипторам должна ограничить запрос до 9 или 8 строк.
        for (int width : new int[]{332, 333}) {
            String sql = "select " + "cast(? as varchar2(4000)) as w, ".repeat(29)
                    + DECIMAL + " as d, " + DATE + " as t, cast(? as varchar2(" + width + ")) as s from dual";
            try (var q = c.prepareStatement(sql)) {
                q.setFetchSize(1024);
                for (int i = 1; i <= 29; i++) q.setNull(i, Types.VARCHAR);
                q.setString(30, "x");
                try (var rs = q.executeQuery()) {
                    check(rs.next() && rs.getString(29) == null && rs.wasNull());
                    check(rs.getString(30).equals("-12.31") && LEAP.equals(rs.getObject(31)));
                    check(rs.getString(32).equals("x") && !rs.next());
                }
            }
        }
    }

    static void run(int port) throws Exception {
        var options = new Properties();
        options.setProperty("protocolVersion", "7");
        String url = "jdbc:altoradb://127.0.0.1:" + port;
        try (var a = DriverManager.getConnection(url, options)) {
            try (var legacy = DriverManager.getConnection(url)) {
                mixed(a, legacy);
            }
            boundaries(a);
            wide(a);
            try (var b = DriverManager.getConnection(url, options)) {
                JdbcTest.scenarios(a, b);
            }
        }
        System.out.println("OK JDBC v7, DUAL, DATE, NUMBER, совместная работа с v6 и сценарии T-007");
    }
}
