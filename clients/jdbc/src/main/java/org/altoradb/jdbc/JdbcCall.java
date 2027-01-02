package org.altoradb.jdbc;

import java.sql.CallableStatement;
import java.sql.SQLException;
import java.sql.Types;
import java.util.ArrayList;
import java.util.Arrays;

/** Позиционные IN и OUT v12. Вызов не завершает транзакцию. */
final class JdbcCall extends JdbcHandle<CallableStatement> {
    private final JdbcConnection connection;
    private final V6Session.Plan plan;
    private final Object[] inputs;
    // Для IN отмечаем привязку (в том числе NULL), для OUT — регистрацию.
    private final boolean[] ready;
    private Object[] outputs;
    private int lastRead = -1;

    JdbcCall(JdbcConnection connection, JdbcSql sql) throws SQLException {
        super(connection.session, CallableStatement.class);
        this.connection = connection;
        int count = sql.parameters().size();
        plan = session.prepareCall(sql.text(), count, sql.functionCall());
        inputs = new Object[count];
        ready = new boolean[count];
    }

    private int position(Object key, boolean out, Object type) throws SQLException {
        if (!(key instanceof Integer index)) throw unsupported("Именованные параметры");
        if (index < 1 || index > ready.length || plan.slots().get(index - 1).isOut() != out) {
            throw new SQLException("Неверная позиция параметра", "07009");
        }
        if (!(type instanceof Integer t) || t != plan.slots().get(index - 1).jdbcType()) {
            throw unsupported("Тип параметра");
        }
        return index - 1;
    }

    private void resetOutput() {
        outputs = null;
        lastRead = -1;
    }

    private void clearParameters() {
        Arrays.fill(inputs, null);
        for (int i = 0; i < ready.length; i++) {
            if (!plan.slots().get(i).isOut()) ready[i] = false;
        }
        resetOutput();
    }

    private void execute(Object[] args) throws SQLException {
        resetOutput();
        if (args.length != 0) throw unsupported("execute");
        var in = new ArrayList<>();
        for (int i = 0; i < ready.length; i++) {
            if (!ready[i]) throw new SQLException("Задайте IN и зарегистрируйте OUT", "07001");
            if (!plan.slots().get(i).isOut()) in.add(inputs[i]);
        }
        // Ответ содержит только OUT в порядке плана. Восстанавливаем позиции JDBC.
        var out = session.executeCall(plan, in).iterator();
        outputs = new Object[ready.length];
        for (int i = 0; i < ready.length; i++) {
            if (plan.slots().get(i).isOut()) outputs[i] = out.next();
        }
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        switch (method) {
            case "getConnection": return connection.jdbc;
            case "getWarnings", "clearWarnings", "getResultSet": return null;
            case "getUpdateCount": return -1;
            case "getLargeUpdateCount": return -1L;
            case "clearParameters":
                clearParameters();
                return null;
            case "setLong", "setString", "setNull": {
                if (args.length != 2) throw unsupported(method);
                Object type = switch (method) {
                    case "setLong" -> Types.NUMERIC;
                    case "setString" -> Types.VARCHAR;
                    default -> args[1];
                };
                int index = position(args[0], false, type);
                inputs[index] = method.equals("setNull") ? null : args[1];
                ready[index] = true;
                return null;
            }
            case "registerOutParameter":
                if (args.length != 2) throw unsupported(method);
                ready[position(args[0], true, args[1])] = true;
                return null;
            case "execute":
                execute(args);
                return false;
            case "getLong", "getString": {
                boolean number = method.equals("getLong");
                int index = position(args[0], true, number ? Types.NUMERIC : Types.VARCHAR);
                if (outputs == null) throw new SQLException("Нет результата вызова", "HY010");
                lastRead = index;
                if (number && outputs[index] == null) return 0L;
                return outputs[index];
            }
            case "wasNull":
                if (lastRead < 0) throw new SQLException("Сначала прочитайте OUT", "HY010");
                return outputs[lastRead] == null;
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
        clearParameters();
        if (!session.isClosed()) session.release(plan);
    }
}
