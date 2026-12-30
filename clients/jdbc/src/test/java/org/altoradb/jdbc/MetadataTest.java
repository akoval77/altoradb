package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.List;
import java.util.Objects;
import java.util.Set;

/** Сверка с T-007, прямым чтением ALT-54 и контрактом JDBC 4.3. */
final class MetadataTest {
    private static final String CREATE = "create table app.t(id number primary key,label varchar2(8),grp number not null)";
    private static final String TYPE_INFO = "TYPE_NAME DATA_TYPE PRECISION LITERAL_PREFIX LITERAL_SUFFIX "
            + "CREATE_PARAMS NULLABLE CASE_SENSITIVE SEARCHABLE UNSIGNED_ATTRIBUTE FIXED_PREC_SCALE "
            + "AUTO_INCREMENT LOCAL_TYPE_NAME MINIMUM_SCALE MAXIMUM_SCALE SQL_DATA_TYPE SQL_DATETIME_SUB NUM_PREC_RADIX";
    private static final String SCHEMAS = "TABLE_SCHEM TABLE_CATALOG";
    private static final String TABLES = "TABLE_CAT TABLE_SCHEM TABLE_NAME TABLE_TYPE REMARKS TYPE_CAT TYPE_SCHEM "
            + "TYPE_NAME SELF_REFERENCING_COL_NAME REF_GENERATION";
    private static final String COLUMNS = "TABLE_CAT TABLE_SCHEM TABLE_NAME COLUMN_NAME DATA_TYPE TYPE_NAME "
            + "COLUMN_SIZE BUFFER_LENGTH DECIMAL_DIGITS NUM_PREC_RADIX NULLABLE REMARKS COLUMN_DEF SQL_DATA_TYPE "
            + "SQL_DATETIME_SUB CHAR_OCTET_LENGTH ORDINAL_POSITION IS_NULLABLE SCOPE_CATALOG SCOPE_SCHEMA "
            + "SCOPE_TABLE SOURCE_DATA_TYPE IS_AUTOINCREMENT IS_GENERATEDCOLUMN";
    private static final String KEYS = "TABLE_CAT TABLE_SCHEM TABLE_NAME COLUMN_NAME KEY_SEQ PK_NAME";

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Несоответствие метаданных JDBC");
    }

    private static void shape(ResultSet rows, String fields) throws SQLException {
        var md = rows.getMetaData();
        String[] names = fields.split(" ");
        check(rows.getStatement() == null && md.getColumnCount() == names.length);
        for (int i = 1; i <= names.length; i++) {
            String name = names[i - 1];
            check(md.getColumnName(i).equals(name) && md.getColumnLabel(i).equals(name) && rows.findColumn(name) == i);
            int type = switch (name) {
                case "DATA_TYPE", "PRECISION", "COLUMN_SIZE", "BUFFER_LENGTH", "DECIMAL_DIGITS", "NUM_PREC_RADIX",
                        "SQL_DATA_TYPE", "SQL_DATETIME_SUB", "CHAR_OCTET_LENGTH", "ORDINAL_POSITION" -> Types.INTEGER;
                case "NULLABLE" -> fields.equals(TYPE_INFO) ? Types.SMALLINT : Types.INTEGER;
                case "KEY_SEQ", "SOURCE_DATA_TYPE", "SEARCHABLE", "MINIMUM_SCALE", "MAXIMUM_SCALE" -> Types.SMALLINT;
                case "CASE_SENSITIVE", "UNSIGNED_ATTRIBUTE", "FIXED_PREC_SCALE", "AUTO_INCREMENT" -> Types.BOOLEAN;
                default -> Types.VARCHAR;
            };
            Class<?> javaType = switch (type) {
                case Types.INTEGER -> Integer.class;
                case Types.SMALLINT -> Short.class;
                case Types.BOOLEAN -> Boolean.class;
                default -> String.class;
            };
            check(md.getColumnType(i) == type && md.getColumnClassName(i).equals(javaType.getName()));
            check(md.isSigned(i) == (type == Types.INTEGER || type == Types.SMALLINT));
            check(md.isCaseSensitive(i) == (type == Types.VARCHAR));
            boolean nullable = switch (fields) {
                case TYPE_INFO -> Set.of(4, 5, 6, 13, 14, 15, 16, 17, 18).contains(i);
                case SCHEMAS -> i == 2;
                case TABLES -> i == 1 || i >= 5;
                case KEYS -> i == 1 || i == 6;
                case COLUMNS -> Set.of(1, 8, 9, 10, 12, 13, 14, 15, 16, 19, 20, 21, 22).contains(i);
                default -> false;
            };
            check(md.isNullable(i) == (nullable ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls));
        }
    }

    private static void row(ResultSet result, Object... values) throws SQLException {
        check(result.next() && result.getMetaData().getColumnCount() == values.length);
        for (int i = 0; i < values.length; i++) {
            String label = result.getMetaData().getColumnLabel(i + 1);
            check(Objects.equals(values[i], result.getObject(i + 1)) && result.wasNull() == (values[i] == null));
            check(Objects.equals(values[i], result.getObject(label)) && result.wasNull() == (values[i] == null));
        }
    }

    private static void end(ResultSet result) throws SQLException {
        check(!result.next() && !result.next());
    }

    private static void empty(ResultSet result, String fields) throws SQLException {
        try (result) {
            shape(result, fields);
            end(result);
        }
    }

    private static void emptyCatalog(DatabaseMetaData md) throws SQLException {
        empty(md.getSchemas(), SCHEMAS);
        empty(md.getTables(null, null, "%", null), TABLES);
        empty(md.getColumns(null, null, "%", "%"), COLUMNS);
        empty(md.getPrimaryKeys(null, null, "T"), KEYS);
    }

    private static void driver(Connection c, DatabaseMetaData md, String url) throws SQLException {
        var driver = DriverManager.getDriver(url);
        check(md.getURL().equals(url) && md.getConnection() == c && md.getUserName().equals("ALTORA"));
        check(md.getDriverMajorVersion() == driver.getMajorVersion() && md.getDriverMinorVersion() == driver.getMinorVersion());
        check(md.getDatabaseProductName().equals("AltoraDB"));
        check(md.getDatabaseProductVersion().startsWith(md.getDatabaseMajorVersion() + "." + md.getDatabaseMinorVersion() + "."));
        check(md.getJDBCMajorVersion() == 4 && md.getJDBCMinorVersion() == 3);
        check(md.supportsTransactions() && md.dataDefinitionCausesTransactionCommit() && md.supportsSavepoints());
        check(md.supportsTransactionIsolationLevel(c.getTransactionIsolation()) && !md.supportsBatchUpdates());
        check(!md.supportsTransactionIsolationLevel(Connection.TRANSACTION_SERIALIZABLE));
        check(md.supportsResultSetHoldability(c.getHoldability()) && md.supportsOpenCursorsAcrossCommit());
        check(md.supportsResultSetConcurrency(ResultSet.TYPE_FORWARD_ONLY, ResultSet.CONCUR_READ_ONLY));
        check(!md.supportsResultSetConcurrency(ResultSet.TYPE_FORWARD_ONLY, ResultSet.CONCUR_UPDATABLE));
        check(!md.supportsResultSetType(ResultSet.TYPE_SCROLL_INSENSITIVE));
        check(md.storesUpperCaseIdentifiers() && md.getSearchStringEscape().equals("\\"));
        empty(md.getCatalogs(), "TABLE_CAT");
        try (var r = md.getTableTypes()) {
            shape(r, "TABLE_TYPE");
            row(r, "TABLE");
            end(r);
        }
    }

    private static void typeInfo(DatabaseMetaData md) throws SQLException {
        try (var types = md.getTypeInfo()) {
            shape(types, TYPE_INFO);
            check(types.getType() == ResultSet.TYPE_FORWARD_ONLY && types.getConcurrency() == ResultSet.CONCUR_READ_ONLY);
            row(types, "NUMBER", Types.NUMERIC, 19, null, null, null, (short) DatabaseMetaData.typeNullable,
                    false, (short) DatabaseMetaData.typePredBasic, false, false, false, null,
                    (short) 0, (short) 0, null, null, 10);
            check(!types.getBoolean("CASE_SENSITIVE") && !types.wasNull());
            check(types.getString(8).equals("false") && types.getMetaData().getColumnDisplaySize(8) == 5);
            check(types.getShort("MAXIMUM_SCALE") == 0 && !types.wasNull());
            check(types.getString("CREATE_PARAMS") == null && types.wasNull());
            row(types, "VARCHAR2", Types.VARCHAR, 4000, "'", "'", "length", (short) DatabaseMetaData.typeNullable,
                    true, (short) DatabaseMetaData.typePredBasic, false, false, false, null,
                    null, null, null, null, null);
            check(types.getBoolean(8) && types.getObject("CASE_SENSITIVE", Boolean.class));
            check(types.getInt("CASE_SENSITIVE") == 1);
            check(types.getShort("MINIMUM_SCALE") == 0 && types.wasNull());
            check(types.getInt("NUM_PREC_RADIX") == 0 && types.wasNull());
            end(types);
        }
    }

    private static void direct(Connection c, int width) throws SQLException {
        try (var s = c.createStatement();
             var tables = s.executeQuery("select owner, table_name from sys.all_tables")) {
            row(tables, "APP", "T");
            end(tables);
            try (var columns = s.executeQuery("select * from sys.all_tab_columns order by column_id")) {
                row(columns, "APP", "T", "ID", BigDecimal.ONE, "NUMBER", null, "N", "Y");
                row(columns, "APP", "T", "LABEL", BigDecimal.valueOf(2), "VARCHAR2", BigDecimal.valueOf(width), "Y", "N");
                row(columns, "APP", "T", "GRP", BigDecimal.valueOf(3), "NUMBER", null, "N", "N");
                end(columns);
            }
        }
    }

    private static void description(ResultSet r, int width) throws SQLException {
        try (r) {
            shape(r, COLUMNS);
            row(r, null, "APP", "T", "ID", Types.NUMERIC, "NUMBER", 19, null, 0, 10, DatabaseMetaData.columnNoNulls,
                    null, null, null, null, null, 1, "NO", null, null, null, null, "NO", "NO");
            check(r.getInt("CHAR_OCTET_LENGTH") == 0 && r.wasNull());
            check(r.getBigDecimal("COLUMN_SIZE").equals(BigDecimal.valueOf(19)) && !r.wasNull());
            row(r, null, "APP", "T", "LABEL", Types.VARCHAR, "VARCHAR2", width, null, null, null,
                    DatabaseMetaData.columnNullable, null, null, null, null, width, 2, "YES", null, null, null, null, "NO", "NO");
            check(r.getObject("DECIMAL_DIGITS", Integer.class) == null && r.wasNull());
            row(r, null, "APP", "T", "GRP", Types.NUMERIC, "NUMBER", 19, null, 0, 10, DatabaseMetaData.columnNoNulls,
                    null, null, null, null, null, 3, "NO", null, null, null, null, "NO", "NO");
            end(r);
        }
    }

    private static void table(ResultSet r, String owner, String name) throws SQLException {
        row(r, null, owner, name, "TABLE", null, null, null, null, null, null);
    }

    private static void filters(Statement ddl, DatabaseMetaData md) throws SQLException {
        ddl.execute("create table altora.t(id number not null, code varchar2(8) primary key)");
        ddl.execute("create table app.t_x(id number not null)");
        ddl.execute("create table app.t$x(c_z number primary key)");
        try (var r = md.getSchemas("", "%A%")) {
            row(r, "ALTORA", null);
            row(r, "APP", null);
            end(r);
        }
        try (var r = md.getTables(null, null, null, new String[]{"VIEW", "TABLE"})) {
            shape(r, TABLES);
            table(r, "ALTORA", "T");
            table(r, "APP", "T");
            table(r, "APP", "T$X");
            table(r, "APP", "T_X");
            end(r);
        }
        try (var r = md.getTables("", "A_P", "T_X", null)) {
            table(r, "APP", "T$X");
            table(r, "APP", "T_X");
            end(r);
        }
        try (var r = md.getTables(null, "A%P", "T\\_X", null)) {
            table(r, "APP", "T_X");
            end(r);
        }
        try (var r = md.getColumns(null, "A%%", "T$%", "C\\__")) {
            check(r.next() && r.getString("COLUMN_NAME").equals("C_Z"));
            end(r);
        }
        try (var r = md.getColumns(null, null, "T", "ID")) {
            check(r.next() && r.getString("TABLE_SCHEM").equals("ALTORA") && r.getInt("ORDINAL_POSITION") == 1);
            check(r.next() && r.getString("TABLE_SCHEM").equals("APP") && r.getInt("ORDINAL_POSITION") == 1);
            end(r);
        }
        try (var r = md.getPrimaryKeys("", null, "T")) {
            shape(r, KEYS);
            row(r, null, "ALTORA", "T", "CODE", (short) 1, null);
            check(r.getObject(5, Short.class) == 1 && r.getShort("key_seq") == 1);
            row(r, null, "APP", "T", "ID", (short) 1, null);
            end(r);
        }
        empty(md.getSchemas("CAT", null), SCHEMAS);
        empty(md.getSchemas(null, ""), SCHEMAS);
        empty(md.getTables(null, "app", "%", null), TABLES);
        empty(md.getTables(null, null, "", null), TABLES);
        empty(md.getTables(null, null, "%", new String[]{}), TABLES);
        empty(md.getTables(null, null, "%", new String[]{"VIEW"}), TABLES);
        empty(md.getTables(null, null, "T' OR '1'='1", null), TABLES);
        empty(md.getColumns(null, null, "T", ""), COLUMNS);
        empty(md.getColumns(null, null, "T\\%", null), COLUMNS);
        empty(md.getColumns("CAT", null, "%", "%"), COLUMNS);
        empty(md.getPrimaryKeys(null, "APP", "T_X"), KEYS);
        empty(md.getPrimaryKeys(null, "%", "T"), KEYS);
        empty(md.getPrimaryKeys(null, "", "T"), KEYS);
        empty(md.getPrimaryKeys(null, null, null), KEYS);
        empty(md.getPrimaryKeys(null, "APP", "%"), KEYS);
        ddl.execute("drop table altora.t");
        ddl.execute("drop table app.t_x");
        ddl.execute("drop table app.t$x");
    }

    private static void batches(Statement ddl, DatabaseMetaData md) throws SQLException {
        // Три столбца по 23 таблицы. Превышаем порцию в 64 строки и лимит в 16 планов.
        for (int i = 0; i < 23; i++) {
            ddl.execute("create table app.b" + (10 + i) + "(z number,a number,b number)");
            try (var r = md.getTables(null, "APP", "B%", null)) {
                for (int j = 0; j <= i; j++) table(r, "APP", "B" + (10 + j));
                end(r);
            }
        }
        try (var r = md.getColumns("", null, "B%", null)) {
            for (int i = 0; i < 23; i++) {
                for (String name : List.of("Z", "A", "B")) {
                    check(r.next() && r.getString(3).equals("B" + (10 + i)) && r.getString(4).equals(name));
                }
                ddl.execute("drop table app.b" + (10 + i));
            }
            end(r);
        }
    }

    private static void transaction(Statement other, Connection b) throws SQLException {
        b.setAutoCommit(false);
        try (var s = b.createStatement()) {
            s.executeUpdate("insert into app.t values (1,'a',1)");
            s.executeUpdate("insert into app.t values (2,'b',2)");
            var point = b.setSavepoint();
            s.setFetchSize(1);
            try (var cursor = s.executeQuery("select id from app.t order by id")) {
                check(cursor.next() && cursor.getInt(1) == 1);
                check("ALTORA".equals(b.getSchema()));
                typeInfo(b.getMetaData());
                check(!b.getAutoCommit());
                b.rollback(point);
                description(b.getMetaData().getColumns(null, "APP", "T", null), 8);
                try (var checkVisibility = other.executeQuery("select id from app.t")) {
                    end(checkVisibility);
                }
                check(cursor.next() && cursor.getInt(1) == 2);
                end(cursor);
            }
        }
        b.rollback();
    }

    private static void closed(Connection b, DatabaseMetaData md) throws SQLException {
        var first = md.getSchemas();
        var second = md.getTables(null, null, null, null);
        var third = md.getColumns(null, null, null, null);
        var types = md.getTypeInfo();
        first.close();
        first.close();
        check(first.isClosed() && second.next() && third.next());
        b.close();
        check(second.isClosed() && third.isClosed() && types.isClosed());
        try {
            b.getSchema();
            throw new AssertionError("Схема доступна после закрытия соединения");
        } catch (SQLException expected) {
            check(b.isClosed());
        }
        try {
            md.getTypeInfo();
            throw new AssertionError("Список типов доступен после закрытия соединения");
        } catch (SQLException expected) {
            check(b.isClosed());
        }
        check(md.getDriverMajorVersion() == 0);
        try {
            third.next();
            throw new AssertionError("Снимок доступен после закрытия соединения");
        } catch (SQLException expected) {
            check(b.isClosed());
        }
        try {
            md.getSchemas();
            throw new AssertionError("Чтение словаря после закрытия соединения");
        } catch (SQLException expected) {
            check(b.isClosed());
        }
    }

    static void run(int port) throws SQLException {
        String url = "jdbc:altoradb://127.0.0.1:" + port;
        try (var a = DriverManager.getConnection(url); var b = DriverManager.getConnection(url);
             var ddl = a.createStatement()) {
            var md = b.getMetaData();
            driver(b, md, url);
            typeInfo(md);
            check("ALTORA".equals(b.getSchema()));
            emptyCatalog(md);
            ddl.execute(CREATE);
            direct(b, 8);
            transaction(ddl, b);
            filters(ddl, md);
            batches(ddl, md);
            var old = md.getColumns(null, null, null, null);
            ddl.execute("drop table app.t");
            emptyCatalog(md);
            ddl.execute(CREATE.replace("(8)", "(16)"));
            direct(b, 16);
            description(md.getColumns(null, null, null, null), 16);
            description(old, 8);
            closed(b, md);
            ddl.execute("drop table app.t");
        }
        System.out.println("OK JDBC DatabaseMetaData, словарь ALT-54, фильтры, снимки и смена DDL");
    }
}
