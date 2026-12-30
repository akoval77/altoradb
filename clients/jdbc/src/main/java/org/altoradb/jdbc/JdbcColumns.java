package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.util.List;

/** Только описание плана P. Оно остаётся доступным после закрытия курсора. */
record JdbcColumns(List<V6Session.Column> columns) implements ResultSetMetaData {
    V6Session.Column column(int index) throws SQLException {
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
    @Override public boolean isSigned(int i) throws SQLException { return column(i).width() == 0; }
    @Override public int getColumnType(int i) throws SQLException { return isSigned(i) ? Types.NUMERIC : Types.VARCHAR; }
    @Override public String getColumnTypeName(int i) throws SQLException { return isSigned(i) ? "NUMBER" : "VARCHAR2"; }
    @Override public String getColumnClassName(int i) throws SQLException {
        return (isSigned(i) ? BigDecimal.class : String.class).getName();
    }

    @Override public int getPrecision(int i) throws SQLException { return isSigned(i) ? 19 : column(i).width(); }
    @Override public int getScale(int i) throws SQLException { column(i); return 0; }
    @Override public int getColumnDisplaySize(int i) throws SQLException { return isSigned(i) ? 20 : column(i).width(); }
    @Override public int isNullable(int i) throws SQLException { column(i); return columnNullableUnknown; }
    @Override public String getSchemaName(int i) throws SQLException { column(i); return ""; }
    @Override public String getCatalogName(int i) throws SQLException { column(i); return ""; }
    @Override public String getTableName(int i) throws SQLException { column(i); return ""; }
    @Override public boolean isReadOnly(int i) throws SQLException { column(i); return true; }
    @Override public boolean isWritable(int i) throws SQLException { column(i); return false; }
    @Override public boolean isDefinitelyWritable(int i) throws SQLException { column(i); return false; }
    @Override public boolean isCurrency(int i) throws SQLException { column(i); return false; }
    @Override public boolean isAutoIncrement(int i) throws SQLException { column(i); return false; }
    @Override public boolean isCaseSensitive(int i) throws SQLException { return !isSigned(i); }
    @Override public boolean isSearchable(int i) throws SQLException { column(i); return true; }
    @Override public boolean isWrapperFor(Class<?> type) { return type != null && type.isInstance(this); }
    @Override public <T> T unwrap(Class<T> type) throws SQLException {
        if (!isWrapperFor(type)) throw JdbcHandle.unsupported("unwrap");
        return type.cast(this);
    }
}
