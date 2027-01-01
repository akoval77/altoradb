package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.sql.JDBCType;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.Statement;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Arrays;

final class JdbcStatement extends JdbcHandle<Statement> {
    private static final Object UNSET = new Object();
    private static final BigInteger NO_COUNT = BigInteger.valueOf(-1);
    private final JdbcConnection connection;
    private final JdbcSql prepared;
    private final Object[] values;
    private volatile V6Session.Plan plan;
    private JdbcRows rows;
    private BigInteger count = NO_COUNT;
    private SQLWarning warning;
    private int fetchSize;

    JdbcStatement(JdbcConnection connection, JdbcSql prepared) throws SQLException {
        super(connection.session, prepared == null ? Statement.class : PreparedStatement.class);
        this.connection = connection;
        this.prepared = prepared;
        values = new Object[prepared == null ? 0 : prepared.parameters().size()];
        Arrays.fill(values, UNSET);
        if (prepared != null) prepare(prepared);
    }

    private void prepare(JdbcSql sql) throws SQLException {
        if (sql.ddl() || sql.transaction()) return;
        V6Session.Plan candidate = session.prepare(sql.text());
        if (!candidate.kind().name().equals(sql.words().get(0))
                || !candidate.parameters().equals(sql.parameters())) {
            session.release(candidate);
            throw new SQLException("Вид плана или параметры не соответствуют SQL");
        }
        plan = candidate;
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        switch (method) {
            case "getConnection": return connection.jdbc;
            case "getMetaData":
                return plan != null && plan.kind() == V6Session.Kind.SELECT ? JdbcColumns.plan(plan.descriptors()) : null;
            case "getResultSetType": return ResultSet.TYPE_FORWARD_ONLY;
            case "getResultSetConcurrency": return ResultSet.CONCUR_READ_ONLY;
            case "getResultSetHoldability": return ResultSet.HOLD_CURSORS_OVER_COMMIT;
            case "getFetchDirection": return ResultSet.FETCH_FORWARD;
            case "setFetchDirection":
                if ((int) args[0] != ResultSet.FETCH_FORWARD) throw unsupported(method);
                return null;
            case "getFetchSize": return fetchSize;
            case "setFetchSize":
                fetchSize = checkedSize((int) args[0]);
                return null;
            case "getWarnings": return warning;
            case "clearWarnings":
                warning = null;
                return null;
            case "getResultSet": return rows == null ? null : rows.jdbc;
            case "getUpdateCount": return updateCount();
            case "getLargeUpdateCount": return largeUpdateCount();
            case "getMoreResults":
                if (args.length != 0 && (int) args[0] != Statement.CLOSE_CURRENT_RESULT
                        && (int) args[0] != Statement.CLOSE_ALL_RESULTS) throw unsupported(method);
                reset();
                return false;
            case "clearParameters":
                Arrays.fill(values, UNSET);
                return null;
            case "setNull", "setObject", "setString", "setInt", "setLong", "setShort", "setByte", "setBigDecimal":
                bind(method, args);
                return null;
            case "execute", "executeUpdate", "executeLargeUpdate", "executeQuery":
                return run(method, args);
            default: throw unsupported(method);
        }
    }

    static int checkedSize(int size) throws SQLException {
        if (size < 0 || size > 1024) throw new SQLDataException("Недопустимый размер порции");
        return size;
    }

    private void bind(String method, Object[] args) throws SQLException {
        int index = (int) args[0];
        if (index < 1 || index > values.length) throw new SQLException("Нет такого параметра", "07009");
        boolean isNull = method.equals("setNull");
        Object value = isNull ? null : args[1];
        int target = Types.NUMERIC;
        if (isNull || args.length > 2) {
            if (args.length != (isNull ? 2 : 3)) throw unsupported(method);
            Object type = args[args.length - 1];
            if (type instanceof Integer code) target = code;
            else if (type instanceof JDBCType jdbcType && plan.acceptsDecimal()) target = jdbcType.getVendorTypeNumber();
            else throw unsupported(method);
            switch (target) {
                case Types.NUMERIC, Types.DECIMAL, Types.INTEGER, Types.BIGINT, Types.SMALLINT, Types.TINYINT:
                    if (value != null && !(value instanceof Number)) throw unsupported(method);
                    break;
                case Types.VARCHAR:
                    if (value != null && !(value instanceof String)) throw unsupported(method);
                    break;
                case Types.TIMESTAMP:
                    if (!plan.acceptsDate() || (value != null && !(value instanceof LocalDateTime))) {
                        throw unsupported(method);
                    }
                    break;
                case Types.NULL:
                    if (value != null) throw unsupported(method);
                    break;
                default: throw unsupported(method);
            }
        }
        try {
            if (value instanceof BigDecimal n) {
                if (plan.acceptsDecimal() && (target == Types.NUMERIC || target == Types.DECIMAL)) {
                    Wire.checkDecimal(n);
                } else {
                    value = exactLong(n);
                }
            } else if (value instanceof BigInteger n) value = n.longValueExact();
            else if (value instanceof Integer || value instanceof Short || value instanceof Byte) {
                value = ((Number) value).longValue();
            } else if (value instanceof LocalDateTime date) {
                if (!plan.acceptsDate()) throw unsupported(method);
                Wire.checkDate(date);
            } else if (value != null && !(value instanceof Long || value instanceof String)) {
                throw unsupported(method);
            }
            if (value instanceof Long n) {
                // На проводе для всех целых один i64. Ограничение целевого
                // JDBC-типа нужно проверить до сохранения привязки.
                switch (target) {
                    case Types.INTEGER -> Math.toIntExact(n);
                    case Types.SMALLINT -> BigDecimal.valueOf(n).shortValueExact();
                    case Types.TINYINT -> BigDecimal.valueOf(n).byteValueExact();
                    default -> { }
                }
            }
        } catch (ArithmeticException e) {
            throw new SQLDataException("Значение не представимо в целевом целом типе", "22003", e);
        }
        values[index - 1] = value;
    }

    private static long exactLong(BigDecimal n) {
        if (n.signum() == 0) return 0;
        // Не строим степень десяти для заведомо неподходящих крайних масштабов.
        long digits = (long) n.precision() - n.scale();
        if (digits < 1 || digits > 19) throw new ArithmeticException();
        return n.longValueExact();
    }

    private Object run(String method, Object[] args) throws SQLException {
        warning = null;
        if (prepared != null && args.length != 0) throw unsupported("Замена SQL подготовленного оператора");
        if (args.length > 1 && !Integer.valueOf(Statement.NO_GENERATED_KEYS).equals(args[1])) {
            throw unsupported("Возврат ключей");
        }
        reset();
        JdbcSql sql = prepared;
        if (sql == null) {
            sql = JdbcSql.parse((String) args[0], session.packages());
            if (!sql.parameters().isEmpty()) throw new SQLException("Параметрам нужен PreparedStatement", "07001");
            prepare(sql);
        }
        try {
            boolean query = plan != null && plan.kind() == V6Session.Kind.SELECT;
            if (!method.equals("execute") && query != method.equals("executeQuery")) {
                throw new SQLException("Метод не соответствует виду оператора");
            }
            for (Object value : values) {
                if (value == UNSET) throw new SQLException("Не задан параметр", "07001");
            }
            if (plan == null) {
                warning = connection.command(sql);
                count = BigInteger.ZERO;
            } else {
                V6Session.Result result = session.execute(plan, Arrays.asList(values));
                if (result instanceof V6Session.Cursor cursor) {
                    rows = new JdbcRows(this, cursor, plan, fetchSize);
                } else {
                    connection.afterDml();
                    count = ((V6Session.Count) result).rows();
                }
            }
        } catch (SQLException failure) {
            if (prepared == null) {
                try {
                    release();
                } catch (SQLException cleanup) {
                    failure.addSuppressed(cleanup);
                }
            }
            throw failure;
        }
        if (prepared == null && rows == null) release();
        return switch (method) {
            case "execute" -> rows != null;
            case "executeQuery" -> rows.jdbc;
            case "executeLargeUpdate" -> largeUpdateCount();
            default -> updateCount();
        };
    }

    private int updateCount() throws SQLDataException {
        if (count.bitLength() > 31) throw new SQLDataException("Счётчик не помещается в int", "22003");
        return count.intValue();
    }

    private long largeUpdateCount() throws SQLDataException {
        if (count.bitLength() > 63) throw new SQLDataException("Счётчик не помещается в long", "22003");
        return count.longValue();
    }

    @Override void cancel() throws SQLException {
        V6Session.Plan active = plan;
        if (active != null) session.cancel(active);
    }

    private void release() throws SQLException {
        V6Session.Plan old = plan;
        plan = null;
        if (old != null && !session.isClosed()) session.release(old);
    }

    void closeRows(V6Session.Cursor cursor) throws SQLException {
        rows = null;
        try {
            if (!session.isClosed()) session.closeCursor(cursor);
        } finally {
            if (prepared == null) release();
        }
    }

    private void reset() throws SQLException {
        count = NO_COUNT;
        if (rows != null) rows.close();
    }

    @Override void close() throws SQLException {
        if (closed) return;
        closed = true;
        connection.forget(this);
        Arrays.fill(values, UNSET);
        try {
            reset();
        } finally {
            release();
        }
    }
}
