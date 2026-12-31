package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.JDBCType;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.List;

/** Описание плана P или локального снимка. Доступно после закрытия курсора. */
record JdbcColumns(List<Field> columns) implements ResultSetMetaData {
    static final int NUMBER_PRECISION = 19;
    static final int DATE_PRECISION = 19;

    record Field(String name, JDBCType type, int precision, int scale, int nullable) {
        Field(String name, JDBCType type, int precision, int nullable) {
            this(name, type, precision, 0, nullable);
        }
    }

    static JdbcColumns plan(List<V6Session.Descriptor> description) {
        return new JdbcColumns(description.stream().map(JdbcColumns::field).toList());
    }

    private static Field field(V6Session.Descriptor c) {
        int nullable = switch (c.nullable()) {
            case 0 -> columnNullableUnknown;
            case 1 -> columnNoNulls;
            case 2 -> columnNullable;
            default -> throw new AssertionError(c.nullable());
        };
        return switch (c.tag()) {
            case 1 -> new Field(c.name(), JDBCType.NUMERIC, NUMBER_PRECISION, nullable);
            case 2 -> new Field(c.name(), JDBCType.VARCHAR, c.width(), nullable);
            case 3 -> new Field(c.name(), JDBCType.NUMERIC, c.precision(), c.scale(), nullable);
            case 4 -> new Field(c.name(), JDBCType.TIMESTAMP, DATE_PRECISION, nullable);
            default -> throw new AssertionError(c.tag());
        };
    }

    Field column(int index) throws SQLException {
        if (index < 1 || index > columns.size()) throw new SQLException("Нет такого столбца", "07009");
        return columns.get(index - 1);
    }

    int find(String name) throws SQLException {
        for (int i = 1; i <= columns.size(); i++) if (getColumnName(i).equalsIgnoreCase(name)) return i;
        throw new SQLException("Нет такого столбца", "07009");
    }

    @Override public int getColumnCount() { return columns.size(); }
    @Override public String getColumnName(int i) throws SQLException { return column(i).name(); }
    @Override public String getColumnLabel(int i) throws SQLException { return getColumnName(i); }
    @Override public boolean isSigned(int i) throws SQLException {
        return switch (column(i).type()) {
            case NUMERIC, INTEGER, SMALLINT -> true;
            default -> false;
        };
    }
    @Override public int getColumnType(int i) throws SQLException { return column(i).type().getVendorTypeNumber(); }
    @Override public String getColumnTypeName(int i) throws SQLException {
        return switch (column(i).type()) {
            case NUMERIC -> "NUMBER";
            case VARCHAR -> "VARCHAR2";
            case TIMESTAMP -> "DATE";
            default -> column(i).type().getName();
        };
    }
    @Override public String getColumnClassName(int i) throws SQLException {
        return switch (column(i).type()) {
            case NUMERIC -> BigDecimal.class.getName();
            case INTEGER -> Integer.class.getName();
            case SMALLINT -> Short.class.getName();
            case BOOLEAN -> Boolean.class.getName();
            case VARCHAR -> String.class.getName();
            case TIMESTAMP -> LocalDateTime.class.getName();
            default -> throw JdbcHandle.unsupported("Тип столбца");
        };
    }

    @Override public int getPrecision(int i) throws SQLException { return column(i).precision(); }
    @Override public int getScale(int i) throws SQLException { return column(i).scale(); }
    @Override public int getColumnDisplaySize(int i) throws SQLException {
        if (getColumnType(i) == Types.BOOLEAN) return 5; // false
        int precision = getPrecision(i);
        int scale = getScale(i);
        // Знак, при дробном масштабе точка, а для NUMBER(p,p) ещё и ведущий ноль.
        if (scale > 0) return precision + (precision == scale ? 3 : 2);
        return precision + (isSigned(i) ? 1 : 0);
    }
    @Override public int isNullable(int i) throws SQLException { return column(i).nullable(); }
    @Override public String getSchemaName(int i) throws SQLException { column(i); return ""; }
    @Override public String getCatalogName(int i) throws SQLException { column(i); return ""; }
    @Override public String getTableName(int i) throws SQLException { column(i); return ""; }
    @Override public boolean isReadOnly(int i) throws SQLException { column(i); return true; }
    @Override public boolean isWritable(int i) throws SQLException { column(i); return false; }
    @Override public boolean isDefinitelyWritable(int i) throws SQLException { column(i); return false; }
    @Override public boolean isCurrency(int i) throws SQLException { column(i); return false; }
    @Override public boolean isAutoIncrement(int i) throws SQLException { column(i); return false; }
    @Override public boolean isCaseSensitive(int i) throws SQLException { return getColumnType(i) == Types.VARCHAR; }
    @Override public boolean isSearchable(int i) throws SQLException { column(i); return true; }
    @Override public boolean isWrapperFor(Class<?> type) { return type != null && type.isInstance(this); }
    @Override public <T> T unwrap(Class<T> type) throws SQLException {
        if (!isWrapperFor(type)) throw JdbcHandle.unsupported("unwrap");
        return type.cast(this);
    }
}
