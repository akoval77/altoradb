package org.altoradb.jdbc;

import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLWarning;
import java.sql.Savepoint;
import java.sql.Statement;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.WeakHashMap;

final class JdbcConnection extends JdbcHandle<Connection> {
    private final String url;
    // Снимки не владеют ресурсами сервера. Не удерживаем забытые клиентом результаты.
    private final Set<JdbcRows> snapshots = Collections.newSetFromMap(new WeakHashMap<>());
    private final Set<JdbcHandle<? extends Statement>> statements = new HashSet<>();
    private final List<Point> points = new ArrayList<>();
    private int nextId;
    private boolean autoCommit = true;

    JdbcConnection(V6Session session, String url) {
        super(session, Connection.class);
        this.url = url;
    }

    ResultSet snapshot(JdbcColumns columns, List<List<Object>> data) {
        JdbcRows rows = new JdbcRows(this, columns, data);
        snapshots.add(rows);
        return rows.jdbc;
    }

    void forget(JdbcRows rows) { snapshots.remove(rows); }

    private static void checkOptions(Object[] args, int offset) throws SQLException {
        if (args.length == offset) return;
        if (offset == 1 && args.length == 2 && Integer.valueOf(Statement.NO_GENERATED_KEYS).equals(args[1])) return;
        if (args.length >= offset + 2 && (int) args[offset] == ResultSet.TYPE_FORWARD_ONLY
                && (int) args[offset + 1] == ResultSet.CONCUR_READ_ONLY
                && (args.length == offset + 2 || (int) args[offset + 2] == ResultSet.HOLD_CURSORS_OVER_COMMIT)) {
            return;
        }
        throw unsupported("Параметры оператора");
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        switch (method) {
            case "createStatement", "prepareStatement": {
                boolean prepared = method.equals("prepareStatement");
                checkOptions(args, prepared ? 1 : 0);
                JdbcSql sql = prepared ? JdbcSql.parse((String) args[0], session.packages()) : null;
                JdbcStatement statement = new JdbcStatement(this, sql);
                statements.add(statement);
                return statement.jdbc;
            }
            case "prepareCall": {
                if (!session.packages()) throw unsupported(method);
                checkOptions(args, 1);
                JdbcCall call = new JdbcCall(this, JdbcSql.call((String) args[0]));
                statements.add(call);
                return call.jdbc;
            }
            case "getMetaData": return new JdbcMetadata(this, url).jdbc;
            // Сервер вызывает open_session() с начальной схемой ALTORA. В TCP v6–v12 нет смены схемы.
            case "getSchema": return "ALTORA";
            case "getAutoCommit": return autoCommit;
            case "setAutoCommit":
                if (!autoCommit && (boolean) args[0]) finish("COMMIT");
                autoCommit = (boolean) args[0];
                return null;
            case "commit", "rollback":
                manual();
                if (args.length == 0) finish(method);
                else rollbackTo(args[0]);
                return null;
            case "setSavepoint":
                manual();
                return savepoint(args);
            case "getTransactionIsolation": return Connection.TRANSACTION_READ_COMMITTED;
            case "setTransactionIsolation":
                if ((int) args[0] != Connection.TRANSACTION_READ_COMMITTED) throw unsupported(method);
                return null;
            case "isReadOnly": return false;
            case "setReadOnly":
                if ((boolean) args[0]) throw unsupported(method);
                return null;
            case "getHoldability": return ResultSet.HOLD_CURSORS_OVER_COMMIT;
            case "getWarnings", "clearWarnings", "getCatalog": return null;
            default: throw unsupported(method);
        }
    }

    private void manual() throws SQLException {
        if (autoCommit) throw new SQLException("Сначала выключите автофиксацию", "25000");
    }

    void afterDml() throws SQLException {
        if (!autoCommit) return;
        try {
            finish("COMMIT");
        } catch (V6Session.ServerError rejected) {
            // При штатном отказе COMMIT сервер может сохранить запись.
            // Потерянный ответ обрабатывает V6Session, закрывая канал без повтора.
            try {
                finish("ROLLBACK");
            } catch (SQLException rollback) {
                rejected.addSuppressed(rollback);
                try {
                    session.close();
                } catch (SQLException closing) {
                    rejected.addSuppressed(closing);
                }
            }
            throw rejected;
        }
    }

    private void finish(String sql) throws SQLException {
        session.transaction(sql);
        points.clear();
    }

    // Сравнение по ссылке исключает точки другой сессии и устаревшие экземпляры.
    private record Point(String key, String name, int id) implements Savepoint {
        @Override public int getSavepointId() throws SQLException {
            if (name != null) throw new SQLException("Именованная точка");
            return id;
        }

        @Override public String getSavepointName() throws SQLException {
            if (name == null) throw new SQLException("Безымянная точка");
            return name;
        }
    }

    private Point savepoint(Object[] args) throws SQLException {
        String name = args.length == 0 ? null : (String) args[0];
        if (args.length != 0 && (name == null || !name.matches("[a-zA-Z][a-zA-Z0-9_$]{0,29}"))) {
            throw new SQLException("Недопустимое имя точки");
        }
        String key;
        if (name == null) {
            do {
                if (nextId == Integer.MAX_VALUE) throw new SQLException("Исчерпаны номера точек");
                key = "JDBC$" + ++nextId;
            } while (find(key) >= 0);
        } else {
            key = name.toUpperCase(Locale.ROOT);
        }
        session.transaction("SAVEPOINT " + key);
        return remember(new Point(key, name, nextId));
    }

    private int find(String key) {
        for (int i = 0; i < points.size(); i++) if (points.get(i).key.equals(key)) return i;
        return -1;
    }

    private Point remember(Point point) {
        points.removeIf(old -> old.key.equals(point.key));
        points.add(point);
        return point;
    }

    private void rollbackTo(Object arg) throws SQLException {
        if (!(arg instanceof Point point) || points.stream().noneMatch(p -> p == point)) {
            throw new SQLException("Недействительная точка сохранения", "3B001");
        }
        rollbackTo("ROLLBACK TO " + point.key, point.key);
    }

    private void rollbackTo(String sql, String key) throws SQLException {
        int index = find(key);
        try {
            session.transaction(sql);
        } catch (V6Session.ServerError e) {
            // После отказа D или G в новой транзакции уже могли появиться другие точки.
            if (index >= 0 && e.code().equals("NO_SAVEPOINT")) points.remove(index);
            throw e;
        }
        points.subList(index + 1, points.size()).clear();
    }

    SQLWarning command(JdbcSql sql) throws SQLException {
        if (sql.ddl()) {
            // Один и тот же отказ D или G возможен до и после неявного COMMIT.
            // В случае ошибки оставляем проверку точек серверу при ROLLBACK TO.
            SQLWarning warning = null;
            if (sql.packageDdl()) warning = session.packageDdl(sql);
            else session.ddl(sql.text());
            points.clear();
            return warning;
        }
        var words = sql.words();
        if (words.size() == 1) {
            finish(sql.text());
        } else {
            manual();
            String key = words.get(words.size() - 1);
            if (words.get(0).equals("SAVEPOINT")) {
                session.transaction(sql.text());
                remember(new Point(key, key, 0));
            } else {
                rollbackTo(sql.text(), key);
            }
        }
        return null;
    }

    void forget(JdbcHandle<? extends Statement> statement) { statements.remove(statement); }

    @Override void close() throws SQLException {
        if (closed) return;
        closed = true;
        points.clear();
        // C откатывает незавершённую запись и закрывает все планы и курсоры.
        try (session) {
            for (JdbcRows rows : List.copyOf(snapshots)) rows.close();
            SQLException failure = null;
            for (var statement : List.copyOf(statements)) {
                try {
                    statement.close();
                } catch (SQLException e) {
                    if (failure == null) failure = e;
                    else failure.addSuppressed(e);
                }
            }
            if (failure != null) throw failure;
        }
    }
}
