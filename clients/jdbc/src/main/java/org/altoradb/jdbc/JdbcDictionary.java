package org.altoradb.jdbc;

import java.sql.DatabaseMetaData;
import java.sql.JDBCType;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import java.util.TreeSet;

import static java.sql.ResultSetMetaData.columnNoNulls;
import static java.sql.ResultSetMetaData.columnNullable;
import org.altoradb.jdbc.JdbcColumns.Field;

/** Для таблиц один EXECUTE словаря на снимок. Описание типов локальное. Имена и шаблоны пользователя не входят в SQL. */
final class JdbcDictionary {
    private static final int VARCHAR2_LIMIT = 4000;
    private static final String TABLE_SQL = "select owner, table_name from sys.all_tables";
    private static final String COLUMN_SQL = "select owner, table_name, column_name, column_id, "
            + "data_type, data_length, nullable, primary_key from sys.all_tab_columns";

    private static Field text(String name) { return new Field(name, JDBCType.VARCHAR, 30, columnNoNulls); }
    private static Field optional(String name) { return new Field(name, JDBCType.VARCHAR, 30, columnNullable); }
    private static Field integer(String name, int nullable) { return new Field(name, JDBCType.INTEGER, 10, nullable); }
    private static Field small(String name, int nullable) { return new Field(name, JDBCType.SMALLINT, 5, nullable); }
    private static Field bool(String name) { return new Field(name, JDBCType.BOOLEAN, 1, columnNoNulls); }

    private static final JdbcColumns TYPE_INFO = new JdbcColumns(List.of(
            text("TYPE_NAME"), integer("DATA_TYPE", columnNoNulls), integer("PRECISION", columnNoNulls),
            optional("LITERAL_PREFIX"), optional("LITERAL_SUFFIX"), optional("CREATE_PARAMS"),
            small("NULLABLE", columnNoNulls), bool("CASE_SENSITIVE"), small("SEARCHABLE", columnNoNulls),
            bool("UNSIGNED_ATTRIBUTE"), bool("FIXED_PREC_SCALE"), bool("AUTO_INCREMENT"), optional("LOCAL_TYPE_NAME"),
            small("MINIMUM_SCALE", columnNullable), small("MAXIMUM_SCALE", columnNullable),
            integer("SQL_DATA_TYPE", columnNullable), integer("SQL_DATETIME_SUB", columnNullable),
            integer("NUM_PREC_RADIX", columnNullable)));
    static final JdbcColumns CATALOGS = new JdbcColumns(List.of(text("TABLE_CAT")));
    static final JdbcColumns TYPES = new JdbcColumns(List.of(text("TABLE_TYPE")));
    private static final JdbcColumns SCHEMAS = new JdbcColumns(List.of(text("TABLE_SCHEM"), optional("TABLE_CATALOG")));
    private static final JdbcColumns TABLES = new JdbcColumns(List.of(
            optional("TABLE_CAT"), text("TABLE_SCHEM"), text("TABLE_NAME"), text("TABLE_TYPE"),
            optional("REMARKS"), optional("TYPE_CAT"), optional("TYPE_SCHEM"), optional("TYPE_NAME"),
            optional("SELF_REFERENCING_COL_NAME"), optional("REF_GENERATION")));
    private static final JdbcColumns COLUMNS = new JdbcColumns(List.of(
            optional("TABLE_CAT"), text("TABLE_SCHEM"), text("TABLE_NAME"), text("COLUMN_NAME"),
            integer("DATA_TYPE", columnNoNulls), text("TYPE_NAME"), integer("COLUMN_SIZE", columnNoNulls),
            integer("BUFFER_LENGTH", columnNullable), integer("DECIMAL_DIGITS", columnNullable),
            integer("NUM_PREC_RADIX", columnNullable), integer("NULLABLE", columnNoNulls),
            optional("REMARKS"), optional("COLUMN_DEF"), integer("SQL_DATA_TYPE", columnNullable),
            integer("SQL_DATETIME_SUB", columnNullable), integer("CHAR_OCTET_LENGTH", columnNullable),
            integer("ORDINAL_POSITION", columnNoNulls), text("IS_NULLABLE"), optional("SCOPE_CATALOG"),
            optional("SCOPE_SCHEMA"), optional("SCOPE_TABLE"),
            small("SOURCE_DATA_TYPE", columnNullable),
            text("IS_AUTOINCREMENT"), text("IS_GENERATEDCOLUMN")));
    private static final JdbcColumns KEYS = new JdbcColumns(List.of(
            optional("TABLE_CAT"), text("TABLE_SCHEM"), text("TABLE_NAME"), text("COLUMN_NAME"),
            small("KEY_SEQ", columnNoNulls), optional("PK_NAME")));

    private static final Comparator<List<Object>> BY_TABLE = Comparator
            .comparing((List<Object> row) -> (String) row.get(1)).thenComparing(row -> (String) row.get(2));
    private final JdbcConnection connection;

    JdbcDictionary(JdbcConnection connection) { this.connection = connection; }

    // Идентификаторы ALT-54 состоят из ASCII. При несовпадении только последний
    // процент может захватить ещё один символ. Регулярные выражения не нужны.
    private static boolean matches(String pattern, String value) {
        if (pattern == null) return true;
        int p = 0, i = 0, afterPercent = -1, start = 0;
        while (i < value.length()) {
            if (p < pattern.length()) {
                char token = pattern.charAt(p++);
                if (token == '%') {
                    afterPercent = p;
                    start = i;
                    continue;
                }
                boolean wildcard = token == '_';
                if (token == '\\' && p < pattern.length()) token = pattern.charAt(p++);
                if (wildcard || token == value.charAt(i)) {
                    i++;
                    continue;
                }
            }
            if (afterPercent < 0) return false;
            p = afterPercent;
            i = ++start;
        }
        while (p < pattern.length() && pattern.charAt(p) == '%') p++;
        return p == pattern.length();
    }

    @FunctionalInterface
    private interface Visitor {
        void accept(ResultSet row, String owner, String table) throws SQLException;
    }

    private void scan(String catalog, String sql, Visitor visitor) throws SQLException {
        if (catalog != null && !catalog.isEmpty()) return;
        try (var statement = connection.jdbc.createStatement(); var rows = statement.executeQuery(sql)) {
            // Сервер ограничивает объём всех результатов сессии. Ограничиваем
            // также число строк на случай некорректной бесконечной выдачи.
            int count = 0;
            while (rows.next()) {
                if (++count > 65536) throw new SQLException("Превышен размер снимка словаря");
                visitor.accept(rows, required(rows, 1), required(rows, 2));
            }
        }
    }

    ResultSet typeInfo() {
        // Порядок по DATA_TYPE. WHERE поддерживает сравнения без LIKE для обоих типов.
        short nullable = DatabaseMetaData.typeNullable;
        short searchable = DatabaseMetaData.typePredBasic;
        return connection.snapshot(TYPE_INFO, List.of(
                Arrays.asList("NUMBER", Types.NUMERIC, JdbcColumns.NUMBER_PRECISION, null, null, null,
                        nullable, false, searchable, false, false, false, null, (short) 0, (short) 0, null, null, 10),
                Arrays.asList("VARCHAR2", Types.VARCHAR, VARCHAR2_LIMIT, "'", "'", "length",
                        nullable, true, searchable, false, false, false, null, null, null, null, null, null)));
    }

    ResultSet schemas(String catalog, String schemaPattern) throws SQLException {
        var schemas = new TreeSet<String>();
        scan(catalog, TABLE_SQL, (row, owner, table) -> {
            if (matches(schemaPattern, owner)) schemas.add(owner);
        });
        List<List<Object>> data = new ArrayList<>();
        for (String schema : schemas) data.add(Arrays.asList(schema, null));
        return connection.snapshot(SCHEMAS, data);
    }

    ResultSet tables(String catalog, String schemaPattern, String tablePattern, String[] types) throws SQLException {
        List<List<Object>> data = new ArrayList<>();
        if (types == null || Arrays.asList(types).contains("TABLE")) {
            scan(catalog, TABLE_SQL, (row, owner, table) -> {
                if (matches(schemaPattern, owner) && matches(tablePattern, table)) {
                    data.add(Arrays.asList(null, owner, table, "TABLE", null, null, null, null, null, null));
                }
            });
            data.sort(BY_TABLE);
        }
        return connection.snapshot(TABLES, data);
    }

    ResultSet columns(String catalog, String schemaPattern, String tablePattern, String columnPattern)
            throws SQLException {
        List<List<Object>> data = new ArrayList<>();
        scan(catalog, COLUMN_SQL, (row, owner, table) -> {
            String name = required(row, 3);
            if (!matches(schemaPattern, owner) || !matches(tablePattern, table) || !matches(columnPattern, name)) {
                return;
            }
            int ordinal = row.getInt(4);
            String type = row.getString(5);
            boolean number = "NUMBER".equals(type);
            if (!number && !"VARCHAR2".equals(type)) throw new SQLException("Неизвестный тип в словаре");
            int size = number ? JdbcColumns.NUMBER_PRECISION : row.getInt(6);
            if (ordinal < 1 || ordinal > 32 || size < 1 || size > VARCHAR2_LIMIT) {
                throw new SQLException("Недопустимая позиция или ширина в словаре");
            }
            boolean nullable = flag(row, 7);
            data.add(Arrays.asList(null, owner, table, name, number ? Types.NUMERIC : Types.VARCHAR, type,
                    size, null, number ? 0 : null, number ? 10 : null,
                    nullable ? DatabaseMetaData.columnNullable : DatabaseMetaData.columnNoNulls,
                    null, null, null, null, number ? null : size, ordinal, nullable ? "YES" : "NO",
                    null, null, null, null, "NO", "NO"));
        });
        data.sort(BY_TABLE.thenComparingInt(row -> (int) row.get(16)));
        return connection.snapshot(COLUMNS, data);
    }

    private static String required(ResultSet row, int index) throws SQLException {
        String value = row.getString(index);
        if (value == null) throw new SQLException("Нет имени в словаре");
        return value;
    }

    private static boolean flag(ResultSet row, int index) throws SQLException {
        String value = row.getString(index);
        if ("Y".equals(value)) return true;
        if ("N".equals(value)) return false;
        throw new SQLException("Неизвестное значение признака в словаре");
    }

    ResultSet keys(String catalog, String schema, String name) throws SQLException {
        List<List<Object>> data = new ArrayList<>();
        scan(catalog, COLUMN_SQL, (row, owner, table) -> {
            if ((schema == null || schema.equals(owner)) && table.equals(name) && flag(row, 8)) {
                // Ядро поддерживает только одно поле ключа. Имя ограничения отсутствует.
                data.add(Arrays.asList(null, owner, table, required(row, 3), (short) 1, null));
            }
        });
        data.sort(Comparator.comparing((List<Object> row) -> (String) row.get(3)).thenComparing(BY_TABLE));
        return connection.snapshot(KEYS, data);
    }
}
