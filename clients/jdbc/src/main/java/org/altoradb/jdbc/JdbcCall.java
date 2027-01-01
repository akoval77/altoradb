package org.altoradb.jdbc;

import java.sql.CallableStatement;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Collections;

/** Единственная сигнатура v12 — IN NUMBER и OUT NUMBER. Вызов не завершает транзакцию. */
final class JdbcCall extends JdbcHandle<CallableStatement> {
    private final JdbcConnection connection;
    private final V6Session.Plan plan;
    private Long input;
    private boolean bound;
    private boolean registered;
    private Long output;
    private boolean executed;
    private boolean read;

    JdbcCall(JdbcConnection connection, String sql) throws SQLException {
        super(connection.session, CallableStatement.class);
        this.connection = connection;
        plan = session.prepareCall(sql, 2);
    }

    private static void position(Object key, int expected) throws SQLException {
        if (!(key instanceof Integer index)) throw unsupported("Именованные параметры");
        if (index != expected) throw new SQLException("Неверная позиция параметра", "07009");
    }

    private void resetOutput() {
        executed = false;
        read = false;
        output = null;
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        switch (method) {
            case "getConnection": return connection.jdbc;
            case "getWarnings", "clearWarnings", "getResultSet": return null;
            case "getUpdateCount": return -1;
            case "getLargeUpdateCount": return -1L;
            case "clearParameters":
                input = null;
                bound = false;
                resetOutput();
                return null;
            case "setLong", "setNull":
                position(args[0], 1);
                if (method.equals("setNull") && (args.length != 2 || (int) args[1] != Types.NUMERIC)) {
                    throw unsupported(method);
                }
                input = method.equals("setNull") ? null : (Long) args[1];
                bound = true;
                return null;
            case "registerOutParameter":
                position(args[0], 2);
                if (args.length != 2 || !Integer.valueOf(Types.NUMERIC).equals(args[1])) throw unsupported(method);
                registered = true;
                return null;
            case "execute":
                resetOutput();
                if (args.length != 0) throw unsupported(method);
                if (!bound || !registered) throw new SQLException("Задайте IN и зарегистрируйте OUT", "07001");
                output = (Long) session.executeCall(plan, Collections.singletonList(input)).get(0);
                executed = true;
                return false;
            case "getLong":
                position(args[0], 2);
                if (!executed) throw new SQLException("Нет результата вызова", "HY010");
                read = true;
                return output == null ? 0L : output.longValue();
            case "wasNull":
                if (!read) throw new SQLException("Сначала прочитайте OUT", "HY010");
                return output == null;
            default: throw unsupported(method);
        }
    }

    @Override void cancel() throws SQLException {
        session.cancel(plan);
    }

    @Override void close() throws SQLException {
        if (closed) return;
        closed = true;
        connection.forget(this);
        input = null;
        resetOutput();
        if (!session.isClosed()) session.release(plan);
    }
}
