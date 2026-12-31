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
    private static final int MAX_PRECISION = 38;
    private static final int VARCHAR2_LIMIT = 4000;
    private static final String TABLE_SQL = "select owner, table_name from sys.all_tables";
    private static final String COLUMN_FIELDS = "select owner, table_name, column_name, column_id, "
            + "data_type, data_length, nullable, primary_key";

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
    private final boolean typed;
    private final String columnSql;

    JdbcDictionary(JdbcConnection connection) {
        this.connection = connection;
        typed = connection.session.typedTables();
        columnSql = COLUMN_FIELDS + (typed ? ", data_precision, data_scale" : "") + " from sys.all_tab_columns";
    }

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
        // Порядок по DATA_TYPE. WHERE поддерживает сравнения без LIKE.
        short nullable = DatabaseMetaData.typeNullable;
        short searchable = DatabaseMetaData.typePredBasic;
        List<List<Object>> data = new ArrayList<>();
        data.add(Arrays.asList("NUMBER", Types.NUMERIC, typed ? MAX_PRECISION : JdbcColumns.NUMBER_PRECISION,
                null, null, typed ? "precision,scale" : null, nullable, false, searchable, false, false, false,
                null, (short) 0, (short) (typed ? MAX_PRECISION : 0), null, null, 10));
        data.add(Arrays.asList("VARCHAR2", Types.VARCHAR, VARCHAR2_LIMIT, "'", "'", "length",
                nullable, true, searchable, false, false, false, null, null, null, null, null, null));
        if (typed) {
            data.add(Arrays.asList("DATE", Types.TIMESTAMP, JdbcColumns.DATE_PRECISION, null, null, null,
                    nullable, false, searchable, false, false, false, null, null, null, null, null, null));
        }
        return connection.snapshot(TYPE_INFO, data);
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

    private static Integer optionalInt(ResultSet row, int index) throws SQLException {
        int value = row.getInt(index);
        return row.wasNull() ? null : value;
    }

    private record Column(String name, int ordinal, boolean nullable, boolean key,
                          String type, int jdbcType, int size, Integer digits) {}

    // Проверяем весь снимок до фильтрации. У обычного NUMBER обе части пары равны NULL.
    private Column column(ResultSet row) throws SQLException {
        String name = required(row, 3);
        Integer ordinal = optionalInt(row, 4);
        if (ordinal == null || ordinal < 1 || ordinal > 32) throw new SQLException("Недопустимая позиция в словаре");
        String type = row.getString(5);
        Integer length = optionalInt(row, 6);
        boolean nullable = flag(row, 7);
        boolean key = flag(row, 8);
        Integer precision = typed ? optionalInt(row, 9) : null;
        Integer scale = typed ? optionalInt(row, 10) : null;
        if (key && nullable) throw new SQLException("Первичный ключ допускает NULL в словаре");
        if ("NUMBER".equals(type) && length == null) {
            if (precision == null && scale == null) {
                return new Column(name, ordinal, nullable, key, type, Types.NUMERIC, JdbcColumns.NUMBER_PRECISION, 0);
            }
            if (!key && precision != null && scale != null && precision >= 1 && precision <= MAX_PRECISION
                    && scale >= 0 && scale <= precision) {
                return new Column(name, ordinal, nullable, false, type, Types.NUMERIC, precision, scale);
            }
        } else if ("VARCHAR2".equals(type) && length != null && length >= 1 && length <= VARCHAR2_LIMIT
                && precision == null && scale == null) {
            return new Column(name, ordinal, nullable, key, type, Types.VARCHAR, length, null);
        } else if (typed && "DATE".equals(type) && !key && length == null && precision == null && scale == null) {
            return new Column(name, ordinal, nullable, false, type, Types.TIMESTAMP, JdbcColumns.DATE_PRECISION, 0);
        }
        throw new SQLException("Недопустимое описание типа в словаре");
    }

    ResultSet columns(String catalog, String schemaPattern, String tablePattern, String columnPattern)
            throws SQLException {
        List<List<Object>> data = new ArrayList<>();
        scan(catalog, columnSql, (row, owner, table) -> {
            Column c = column(row);
            if (!matches(schemaPattern, owner) || !matches(tablePattern, table) || !matches(columnPattern, c.name)) {
                return;
            }
            data.add(Arrays.asList(null, owner, table, c.name, c.jdbcType, c.type, c.size, null, c.digits,
                    c.jdbcType == Types.NUMERIC ? 10 : null,
                    c.nullable ? DatabaseMetaData.columnNullable : DatabaseMetaData.columnNoNulls,
                    null, null, null, null, c.jdbcType == Types.VARCHAR ? c.size : null, c.ordinal,
                    c.nullable ? "YES" : "NO", null, null, null, null, "NO", "NO"));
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
        scan(catalog, columnSql, (row, owner, table) -> {
            Column c = column(row);
            if ((schema == null || schema.equals(owner)) && table.equals(name) && c.key) {
                // Ядро поддерживает только одно поле ключа. Имя ограничения отсутствует.
                data.add(Arrays.asList(null, owner, table, c.name, (short) 1, null));
            }
        });
        data.sort(Comparator.comparing((List<Object> row) -> (String) row.get(3)).thenComparing(BY_TABLE));
        return connection.snapshot(KEYS, data);
    }
}
