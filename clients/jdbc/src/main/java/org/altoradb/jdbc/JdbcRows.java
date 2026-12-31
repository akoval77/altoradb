package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.ResultSet;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.time.LocalDateTime;
import java.time.format.DateTimeFormatter;
import java.util.Collections;
import java.util.Locale;
import java.util.Iterator;
import java.util.List;

final class JdbcRows extends JdbcHandle<ResultSet> {
    private static final DateTimeFormatter DATE = DateTimeFormatter.ofPattern("uuuu-MM-dd HH:mm:ss", Locale.ROOT);
    private final JdbcConnection snapshotOwner;
    private final JdbcStatement statement;
    private final V6Session.Cursor cursor;
    private final JdbcColumns columns;
    private final int maxBatch;
    private int fetchSize;
    private Iterator<List<Object>> batch = Collections.emptyIterator();
    private List<Object> row;
    private int position;
    private boolean eof;
    private Boolean wasNull;

    JdbcRows(JdbcStatement statement, V6Session.Cursor cursor, V6Session.Plan plan, int size) {
        super(statement.session, ResultSet.class);
        snapshotOwner = null;
        this.statement = statement;
        this.cursor = cursor;
        columns = JdbcColumns.plan(plan.descriptors());
        fetchSize = size;
        maxBatch = plan.maxBatch();
    }

    JdbcRows(JdbcConnection connection, JdbcColumns columns, List<List<Object>> data) {
        super(connection.session, ResultSet.class);
        snapshotOwner = connection;
        statement = null;
        cursor = null;
        this.columns = columns;
        batch = data.iterator();
        maxBatch = 0;
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        switch (method) {
            case "getStatement": return statement == null ? null : statement.jdbc;
            case "getMetaData": return columns;
            case "getType": return ResultSet.TYPE_FORWARD_ONLY;
            case "getConcurrency": return ResultSet.CONCUR_READ_ONLY;
            case "getHoldability": return ResultSet.HOLD_CURSORS_OVER_COMMIT;
            case "getFetchDirection": return ResultSet.FETCH_FORWARD;
            case "setFetchDirection":
                if ((int) args[0] != ResultSet.FETCH_FORWARD) throw unsupported(method);
                return null;
            case "getFetchSize": return fetchSize;
            case "setFetchSize":
                fetchSize = JdbcStatement.checkedSize((int) args[0]);
                return null;
            case "getWarnings", "clearWarnings": return null;
            case "findColumn": return columns.find((String) args[0]);
            case "next": return next();
            case "getRow": return row == null ? 0 : position;
            case "wasNull":
                if (wasNull == null) throw new SQLException("Сначала прочитайте значение");
                return wasNull;
            case "getObject", "getString", "getBoolean", "getBigDecimal", "getInt", "getLong", "getShort", "getByte":
                return value(method, args);
            default: throw unsupported(method);
        }
    }

    private boolean next() throws SQLException {
        if (eof) return false;
        row = null;
        wasNull = null;
        if (!batch.hasNext() && cursor != null) {
            int limit = Math.min(maxBatch, fetchSize == 0 ? 64 : fetchSize);
            batch = session.fetch(cursor, limit).iterator();
        }
        if (!batch.hasNext()) {
            eof = true;
            return false;
        }
        row = batch.next();
        position++;
        return true;
    }

    private Object value(String method, Object[] args) throws SQLException {
        if (row == null) throw new SQLException("Нет текущей строки", "24000");
        int index = args[0] instanceof Integer number ? number : columns.find((String) args[0]);
        columns.column(index);
        Object raw = row.get(index - 1);
        wasNull = raw == null;
        if (method.equals("getObject")) {
            if (args.length == 1 || args[1] == Object.class) {
                return raw instanceof Long n ? BigDecimal.valueOf(n) : raw;
            }
            if (args[1] == LocalDateTime.class) {
                if (raw == null || raw instanceof LocalDateTime) return raw;
                throw unsupported(method);
            }
            if (args[1] == String.class) method = "getString";
            else if (args[1] == Boolean.class) method = "getBoolean";
            else if (args[1] == Long.class) method = "getLong";
            else if (args[1] == Byte.class) method = "getByte";
            else if (args[1] == Short.class) method = "getShort";
            else if (args[1] == Integer.class) method = "getInt";
            else if (args[1] == BigDecimal.class) method = "getBigDecimal";
            else throw unsupported(method);
            if (raw == null) return null;
        } else if (args.length > 1) {
            throw unsupported(method);
        }
        if (method.equals("getString")) {
            if (raw instanceof BigDecimal decimal) return decimal.toPlainString();
            if (raw instanceof LocalDateTime date) return DATE.format(date);
            return raw == null ? null : raw.toString();
        }
        if (raw instanceof LocalDateTime) throw unsupported(method);
        if (method.equals("getBoolean")) {
            if (raw == null) return false;
            if (raw instanceof Boolean flag) return flag;
            throw unsupported(method);
        }
        if (raw instanceof Boolean flag) raw = flag ? 1 : 0;
        if (method.equals("getBigDecimal") && raw == null) return null;
        try {
            BigDecimal number = raw == null ? BigDecimal.ZERO
                    : raw instanceof BigDecimal decimal ? decimal
                    : raw instanceof Number n ? BigDecimal.valueOf(n.longValue()) : new BigDecimal((String) raw);
            return switch (method) {
                case "getBigDecimal" -> number;
                case "getLong" -> number.longValueExact();
                case "getInt" -> number.intValueExact();
                case "getShort" -> number.shortValueExact();
                case "getByte" -> number.byteValueExact();
                default -> throw unsupported(method);
            };
        } catch (NumberFormatException | ArithmeticException e) {
            throw new SQLDataException("Значение не представимо в запрошенном типе", "22003");
        }
    }

    @Override void close() throws SQLException {
        if (closed) return;
        closed = true;
        row = null;
        batch = Collections.emptyIterator();
        if (snapshotOwner != null) snapshotOwner.forget(this);
        else statement.closeRows(cursor);
    }
}
