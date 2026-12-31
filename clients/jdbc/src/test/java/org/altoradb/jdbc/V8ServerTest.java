package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Properties;

import static org.altoradb.jdbc.MetadataTest.row;

/** Две сессии на отдельном сервере с --typed-memory. */
final class V8ServerTest {
    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Неожиданный результат JDBC v8");
    }

    private static String url(int port) { return "jdbc:altoradb://127.0.0.1:" + port; }

    private static Properties options(String version) {
        var options = new Properties();
        if (version != null) options.setProperty("protocolVersion", version);
        return options;
    }

    static void reject(int port, String version) throws SQLException {
        try {
            DriverManager.getConnection(url(port), options(version)).close();
            throw new AssertionError("Принята несовместимая версия");
        } catch (V6Session.ServerError expected) {
            check("BAD_VERSION".equals(expected.code()));
        }
    }

    private static void types(DatabaseMetaData md) throws SQLException {
        short nullable = DatabaseMetaData.typeNullable;
        short searchable = DatabaseMetaData.typePredBasic;
        try (var types = md.getTypeInfo()) {
            row(types, "NUMBER", Types.NUMERIC, 38, null, null, "precision,scale", nullable, false,
                    searchable, false, false, false, null, (short) 0, (short) 38, null, null, 10);
            row(types, "VARCHAR2", Types.VARCHAR, 4000, "'", "'", "length", nullable, true,
                    searchable, false, false, false, null, null, null, null, null, null);
            row(types, "DATE", Types.TIMESTAMP, 19, null, null, null, nullable, false,
                    searchable, false, false, false, null, null, null, null, null, null);
            check(!types.next());
        }
    }

    private static void dictionary(DatabaseMetaData md) throws SQLException {
        try (var columns = md.getColumns(null, "APP", "LEDGER", "%")) {
            row(columns, null, "APP", "LEDGER", "ID", Types.NUMERIC, "NUMBER", 19, null, 0, 10,
                    DatabaseMetaData.columnNoNulls, null, null, null, null, null, 1, "NO",
                    null, null, null, null, "NO", "NO");
            row(columns, null, "APP", "LEDGER", "AMOUNT", Types.NUMERIC, "NUMBER", 5, null, 2, 10,
                    DatabaseMetaData.columnNullable, null, null, null, null, null, 2, "YES",
                    null, null, null, null, "NO", "NO");
            row(columns, null, "APP", "LEDGER", "D", Types.TIMESTAMP, "DATE", 19, null, 0, null,
                    DatabaseMetaData.columnNullable, null, null, null, null, null, 3, "YES",
                    null, null, null, null, "NO", "NO");
            check(!columns.next());
        }
        try (var keys = md.getPrimaryKeys(null, "APP", "LEDGER")) {
            row(keys, null, "APP", "LEDGER", "ID", (short) 1, null);
            check(!keys.next());
        }
    }

    private static void describe(ResultSetMetaData md) throws SQLException {
        check(md.isNullable(1) == ResultSetMetaData.columnNoNulls);
        check(md.getColumnType(2) == Types.NUMERIC && md.getPrecision(2) == 5 && md.getScale(2) == 2);
        check(md.getColumnType(3) == Types.TIMESTAMP && md.getPrecision(3) == 19 && md.getScale(3) == 0);
        check(md.isNullable(2) == ResultSetMetaData.columnNullable && md.isNullable(3) == ResultSetMetaData.columnNullable);
    }

    static void run(int port) throws SQLException {
        reject(port, null);
        reject(port, "6");
        reject(port, "7");
        try (var a = DriverManager.getConnection(url(port), options("8"));
             var b = DriverManager.getConnection(url(port), options("8"));
             var s = a.createStatement()) {
            var md = b.getMetaData();
            types(md);
            s.execute("create table app.bounds(n number(1,0), x number(38,38), v varchar2(4000))");
            try (var columns = md.getColumns(null, "APP", "BOUNDS", "%")) {
                check(columns.next() && columns.getInt("COLUMN_SIZE") == 1);
                check(columns.getInt("DECIMAL_DIGITS") == 0 && !columns.wasNull());
                check(columns.next() && columns.getInt("COLUMN_SIZE") == 38);
                check(columns.getInt("DECIMAL_DIGITS") == 38 && !columns.wasNull());
                check(columns.next() && columns.getInt("CHAR_OCTET_LENGTH") == 4000);
                check(columns.getInt("DECIMAL_DIGITS") == 0 && columns.wasNull());
                check(!columns.next());
            }
            s.execute("drop table app.bounds");
            s.execute("create table app.ledger(id number primary key, amount number(5,2), d date)");
            dictionary(md);
            try (var query = b.prepareStatement("select * from app.ledger order by id")) {
                describe(query.getMetaData());
                query.setFetchSize(1);
                a.setAutoCommit(false);
                s.execute("insert into app.ledger values (1, null, null)");
                s.execute("insert into app.ledger values (2, cast(-12.305 as number(5,2)), "
                        + "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))");
                try (var before = query.executeQuery()) {
                    describe(before.getMetaData());
                    check(!before.next());
                }
                a.commit();
                dictionary(md);
                for (int pass = 0; pass < 2; pass++) {
                    try (var rows = query.executeQuery()) {
                        describe(rows.getMetaData());
                        check(rows.next() && rows.getInt(1) == 1);
                        check(rows.getBigDecimal("AMOUNT") == null && rows.wasNull());
                        check(rows.getObject("D", LocalDateTime.class) == null && rows.wasNull());
                        check(rows.next() && rows.getInt(1) == 2 && !rows.wasNull());
                        check(new BigDecimal("-12.31").equals(rows.getBigDecimal(2)) && !rows.wasNull());
                        var date = LocalDateTime.of(2024, 2, 29, 23, 59, 59);
                        check(date.equals(rows.getObject(3, LocalDateTime.class)) && !rows.wasNull());
                        check(!rows.next());
                    }
                }
            }
            s.execute("drop table app.ledger");
            try (var columns = md.getColumns(null, "APP", "LEDGER", "%")) {
                check(!columns.next());
            }
        }
        System.out.println("OK JDBC v8, две сессии, словарь, NUMBER(p,s), DATE и NULL");
    }
}
