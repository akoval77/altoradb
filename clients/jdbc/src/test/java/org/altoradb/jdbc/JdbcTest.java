package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Statement;
import java.sql.Types;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

/** Повторяем lifecycle и snapshots автономного OCI x86 из table-scenario.h. */
final class JdbcTest {
    private static final String SELECT = "select id,label,grp from app.t order by id";
    private static final String ALL = "select * from app.t order by id";
    private static final String INSERT = "insert into app.t values (?,?,?)";
    private static final String UPDATE = "update app.t set label=? where grp=?";
    private static final String CREATE = "create table app.t(id number primary key,label varchar2(8),grp number not null)";
    private static final String WIDER = CREATE.replace("(8)", "(16)");
    private static final String DROP = "drop table app.t";
    private static final String URL = "jdbc:altoradb://127.0.0.1:";

    @FunctionalInterface
    private interface Action { void run() throws SQLException; }

    private static void error(String expected, Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Не получена ожидаемая ошибка " + expected);
        } catch (SQLException ex) {
            if (expected == null) return;
            if (expected.equals("0A000") && ex instanceof SQLFeatureNotSupportedException) return;
            if (ex instanceof V6Session.ServerError server && server.code().equals(expected)) return;
            throw ex;
        }
    }

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Неожиданный результат JDBC");
    }

    private record Row(int id, String label, int grp) {
        void checkNext(ResultSet rs) throws SQLException {
            check(rs.next());
            check(rs.getLong("id") == id && !rs.wasNull());
            check(Objects.equals(rs.getString(2), label) && rs.wasNull() == (label == null));
            check(Objects.equals(rs.getObject("LABEL"), label) && rs.wasNull() == (label == null));
            check(rs.getObject(3).equals(BigDecimal.valueOf(grp)) && !rs.wasNull());
            check(rs.getObject("grp", Integer.class) == grp);
        }

        void insert(PreparedStatement statement) throws SQLException {
            statement.setInt(1, id);
            if (label == null) statement.setNull(2, Types.VARCHAR);
            else statement.setString(2, label);
            statement.setLong(3, grp);
            check(statement.executeUpdate() == 1 && statement.getLargeUpdateCount() == 1);
        }
    }

    private static void description(ResultSetMetaData md, int width) throws SQLException {
        check(md.getColumnCount() == 3);
        for (int i = 1; i <= 3; i++) {
            String name = List.of("ID", "LABEL", "GRP").get(i - 1);
            check(md.getColumnName(i).equals(name) && md.getColumnLabel(i).equals(name));
            check(md.getColumnType(i) == (i == 2 ? Types.VARCHAR : Types.NUMERIC));
            check(md.getColumnTypeName(i).equals(i == 2 ? "VARCHAR2" : "NUMBER"));
            check(md.getColumnClassName(i).equals((i == 2 ? String.class : BigDecimal.class).getName()));
            check(md.getPrecision(i) == (i == 2 ? width : 19) && md.getScale(i) == 0);
            check(md.isNullable(i) == ResultSetMetaData.columnNullableUnknown && md.getTableName(i).isEmpty());
        }
        error(null, () -> md.getColumnName(4));
    }

    private static void end(ResultSet rs) throws SQLException {
        check(!rs.next() && !rs.next() && rs.getRow() == 0);
        error(null, () -> rs.getString(1));
    }

    private static void visible(PreparedStatement query, List<Row> expected) throws SQLException {
        query.setFetchSize(1);
        try (var rs = query.executeQuery()) {
            check(query.getResultSet() == rs && query.getUpdateCount() == -1);
            check(rs.getFetchSize() == 1 && rs.getStatement() == query);
            for (Row row : expected) row.checkNext(rs);
            end(rs);
        }
    }

    private static void publish(PreparedStatement writer, PreparedStatement reader,
                                List<Row> before, List<Row> after) throws SQLException {
        visible(writer, after);
        visible(reader, before);
        writer.getConnection().commit();
        visible(reader, after);
    }

    private static void lifecycle(Connection a, Connection b) throws SQLException {
        var initial = List.of(new Row(1, "ёж", 7), new Row(2, null, 7), new Row(3, "x", 8));
        var changed = List.of(new Row(1, "y", 7), new Row(2, "y", 7), initial.get(2));
        var remaining = List.of(changed.get(0), changed.get(2));
        try (Statement ddl = a.createStatement()) {
            check(!ddl.execute(CREATE) && ddl.getUpdateCount() == 0);
        }
        try (var writer = a.prepareStatement(ALL);
             var reader = b.prepareStatement(SELECT);
             var ins = a.prepareStatement(INSERT);
             var upd = a.prepareStatement(UPDATE);
             var del = a.prepareStatement("delete from app.t where id=?");
             var conflict = a.prepareStatement("update app.t set id=9 where grp=7")) {
            description(writer.getMetaData(), 8);
            description(reader.getMetaData(), 8);
            check(ins.getMetaData() == null);
            visible(writer, List.of());
            visible(reader, List.of());
            for (int i = 0; i < 3; i++) {
                initial.get(i).insert(ins);
                publish(writer, reader, initial.subList(0, i), initial.subList(0, i + 1));
            }
            upd.setString(1, "y");
            upd.setInt(2, 9);
            check(!upd.execute() && upd.getUpdateCount() == 0);
            publish(writer, reader, initial, initial);
            upd.setBigDecimal(2, BigDecimal.valueOf(7));
            check(upd.executeLargeUpdate() == 2);
            publish(writer, reader, initial, changed);
            error("DUPLICATE_KEY", conflict::execute);
            check(conflict.getUpdateCount() == -1);
            visible(writer, changed);
            visible(reader, changed);
            del.setObject(1, 2);
            check(del.executeUpdate() == 1);
            publish(writer, reader, changed, remaining);
            check(del.executeUpdate() == 0);
            publish(writer, reader, remaining, remaining);
            try (var snapshot = b.createStatement(); var ddl = a.createStatement()) {
                snapshot.setFetchSize(1);
                check(snapshot.execute(SELECT));
                var old = snapshot.getResultSet();
                remaining.get(0).checkNext(old);
                ddl.executeUpdate(DROP);
                error("NO_TABLE", () -> b.prepareStatement(SELECT));
                ddl.executeUpdate(WIDER);
                for (var stmt : List.of(reader, ins, upd, del)) error("STALE_TABLE", stmt::execute);
                remaining.get(1).checkNext(old);
                end(old);
                check(!snapshot.getMoreResults() && old.isClosed());
            }
        }
    }

    private static void snapshots(Connection a, Connection b) throws SQLException {
        var original = List.of(new Row(1, null, 10), new Row(2, null, 20));
        var committed = List.of(original.get(0), new Row(2, null, 200));
        var first = List.of(new Row(1, "a", 10), committed.get(1));
        var both = List.of(first.get(0), new Row(2, "b", 200));
        try (var writer = a.prepareStatement(ALL);
             var reader = b.prepareStatement(SELECT);
             var ins = a.prepareStatement(INSERT);
             var upd = a.prepareStatement(UPDATE);
             var stmt = a.createStatement();
             var old = b.createStatement();
             var own = a.createStatement()) {
            description(writer.getMetaData(), 16);
            description(reader.getMetaData(), 16);
            visible(writer, List.of());
            visible(reader, List.of());
            for (Row row : original) row.insert(ins);
            publish(writer, reader, List.of(), original);
            old.setFetchSize(1);
            var snapshot = old.executeQuery(SELECT);
            original.get(0).checkNext(snapshot);
            check(stmt.executeUpdate("update app.t set grp=200 where id=2") == 1);
            publish(writer, reader, original, committed);
            original.get(1).checkNext(snapshot);
            end(snapshot);
            upd.setString(1, "a");
            upd.setInt(2, 10);
            check(upd.executeUpdate() == 1);
            var point = a.setSavepoint("keep");
            check(point.getSavepointName().equals("keep"));
            upd.setString(1, "b");
            upd.setInt(2, 200);
            check(upd.executeUpdate() == 1);
            visible(writer, both);
            visible(reader, committed);
            own.setFetchSize(1);
            var ownRows = own.executeQuery(SELECT);
            both.get(0).checkNext(ownRows);
            a.rollback(point);
            visible(writer, first);
            visible(reader, committed);
            a.rollback();
            visible(writer, committed);
            visible(reader, committed);
            both.get(1).checkNext(ownRows);
            end(ownRows);
            upd.setString(1, "a");
            upd.setInt(2, 10);
            check(upd.executeUpdate() == 1);
            stmt.execute("savepoint keep");
            error("SYNTAX", () -> stmt.execute("create table bad ("));
            stmt.execute("rollback to keep");
            visible(writer, first);
            visible(reader, committed);
            try (var create = a.prepareStatement("/* ? */ " + CREATE)) {
                visible(reader, committed);
                error("TABLE_EXISTS", create::execute);
            }
            visible(reader, first);
            error("NO_SAVEPOINT", () -> stmt.execute("rollback to keep"));
            a.rollback();
            visible(writer, first);
            visible(reader, first);
            stmt.execute(DROP);
        }
    }

    private static void cancel(Connection a, Connection b) throws Exception {
        try (var owner = a.createStatement(); var blocked = b.createStatement(); var other = b.createStatement()) {
            check(owner.executeUpdate("update app.t set grp=2 where id=1") == 1);
            check(other.executeUpdate("insert into app.t values (2,'x',4)") == 1);
            FutureTask<Integer> task = new FutureTask<>(() ->
                    blocked.executeUpdate("update app.t set grp=3 where id=1"));
            new Thread(task).start();
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (!task.isDone() && System.nanoTime() < deadline) {
                other.cancel();
                blocked.cancel();
                Thread.sleep(10);
            }
            try {
                task.get(1, TimeUnit.SECONDS);
                throw new AssertionError("Ожидалась отмена");
            } catch (ExecutionException e) {
                check(e.getCause() instanceof V6Session.ServerError server && server.code().equals("CANCELLED"));
            }
            blocked.cancel();
            var result = blocked.executeQuery(SELECT);
            new Row(1, null, 1).checkNext(result);
            new Row(2, "x", 4).checkNext(result);
            end(result);
            b.rollback();
            a.rollback();
        }
    }

    private static void overflow(PreparedStatement stmt, Object value, int type) throws SQLException {
        try {
            stmt.setObject(1, value, type);
            throw new AssertionError("Принято значение вне диапазона целевого типа");
        } catch (SQLDataException e) {
            check("22003".equals(e.getSQLState()));
        }
    }

    private static void numericTargets(Connection c) throws SQLException {
        try (var query = c.prepareStatement("select ? as n from sys.dual")) {
            overflow(query, Long.MAX_VALUE, Types.INTEGER);
            for (int type : List.of(Types.INTEGER, Types.SMALLINT, Types.TINYINT, Types.BIGINT)) {
                long max = switch (type) {
                    case Types.INTEGER -> Integer.MAX_VALUE;
                    case Types.SMALLINT -> Short.MAX_VALUE;
                    case Types.TINYINT -> Byte.MAX_VALUE;
                    default -> Long.MAX_VALUE;
                };
                long min = -max - 1;
                overflow(query, BigDecimal.valueOf(max).add(BigDecimal.ONE), type);
                overflow(query, BigDecimal.valueOf(min).subtract(BigDecimal.ONE).toBigIntegerExact(), type);
                overflow(query, new BigDecimal("0.5"), type);
                for (long boundary : new long[]{min, max}) {
                    query.setObject(1, boundary, type);
                    try (var rs = query.executeQuery()) {
                        check(rs.next() && rs.getLong(1) == boundary);
                        end(rs);
                    }
                }
            }
        }
    }

    private static void schemaAndTypes(Connection c) throws SQLException {
        try (var s = c.createStatement()) {
            error("0A000", () -> c.setSchema("APP"));
            error("SYNTAX", () -> s.execute("create table probe(n number(19,0))"));
            error("SYNTAX", () -> s.execute("create table probe(v varchar2)"));
            error("STRING_LENGTH", () -> s.execute("create table probe(v varchar2(0))"));
            error("STRING_LENGTH", () -> s.execute("create table probe(v varchar2(4001))"));
            s.execute("create table probe(n number, a varchar2(1), b varchar2(4000))");
            try (var tables = c.getMetaData().getTables(null, null, "PROBE", null)) {
                check(tables.next() && tables.getString("TABLE_SCHEM").equals(c.getSchema()));
                end(tables);
            }
            try (var cols = c.getMetaData().getColumns(null, c.getSchema(), "PROBE", "%")) {
                check(cols.next() && cols.getInt("DATA_TYPE") == Types.NUMERIC);
                check(cols.next() && cols.getInt("DATA_TYPE") == Types.VARCHAR && cols.getInt("COLUMN_SIZE") == 1);
                check(cols.next() && cols.getString("COLUMN_NAME").equals("B") && cols.getInt("COLUMN_SIZE") == 4000);
                end(cols);
            }
            s.execute("drop table probe");
        }
    }

    private static void additional(Connection a, Connection b) throws Exception {
        try (var s = a.createStatement(); var r = b.createStatement()) {
            s.execute(CREATE);
            error("0A000", () -> a.getMetaData().getIndexInfo(null, "APP", "T", false, false));
            error("0A000", s::executeBatch);
            error("0A000", () -> a.prepareStatement("select :p1,? from sys.dual"));
            error("0A000", () -> a.prepareStatement("begin sys.dbms_output.enable(42); end;"));
            error(null, () -> s.execute("select ? from sys.dual"));
            error(null, () -> s.executeQuery(DROP));
            error(null, () -> s.setFetchSize(1025));
            a.setAutoCommit(true);
            error(null, a::commit);
            error(null, a::setSavepoint);
            String sql = "-- ?\r insert /* ? */ into app.t values (?, 'a''?b', ?) -- ?";
            try (var ins = a.prepareStatement(sql)) {
                error(null, () -> ins.setLong(0, 1));
                error(null, () -> ins.setLong(3, 2));
                error(null, () -> ins.setBigDecimal(2, new BigDecimal("1.1")));
                error("0A000", () -> ins.setObject(1, true));
                error("0A000", () -> ins.execute(DROP));
                ins.setLong(1, 1);
                error(null, ins::execute);
                ins.clearParameters();
                ins.setObject(2, Long.MAX_VALUE);
                error(null, ins::execute);
                ins.setInt(1, 1);
                check(ins.executeUpdate() == 1);
            }
            try (var rs = r.executeQuery(SELECT)) {
                description(rs.getMetaData(), 8);
                check(rs.next() && rs.getString("LABEL").equals("a'?b"));
                check(rs.getLong(3) == Long.MAX_VALUE);
                error(null, () -> rs.getInt("GRP"));
                error("0A000", rs::previous);
                error(null, () -> rs.getString(0));
            }
            a.setAutoCommit(false);
            check(s.executeUpdate("update app.t set label='' where id=1") == 1);
            try (var commit = a.prepareStatement("-- ?\n COMMIT")) {
                var rs = r.executeQuery(SELECT);
                check(rs.next() && rs.getString(2) != null);
                commit.executeUpdate();
                var after = r.executeQuery(SELECT);
                check(rs.isClosed() && after.next() && after.getInt(2) == 0 && after.wasNull());
                check(after.getObject(2, Long.class) == null && after.wasNull());
            }
            var named = a.setSavepoint("jdbc$1");
            var point = a.setSavepoint();
            check(point.getSavepointId() != 1);
            s.execute("savepoint JDBC$1");
            error(null, () -> a.rollback(named));
            error(null, () -> b.rollback(point));
            error(null, () -> a.setSavepoint("a; commit"));
            var previous = a.setSavepoint("x");
            var next = a.setSavepoint("X");
            error(null, () -> a.rollback(previous));
            a.rollback(point);
            error(null, () -> a.rollback(next));
            check(s.executeUpdate("update app.t set grp=1 where id=1") == 1);
            a.setAutoCommit(true);
            var result = r.executeQuery(SELECT);
            check(result.next() && result.getInt(3) == 1);
            a.setAutoCommit(false);
            error(null, () -> a.rollback(point));
            for (int i = 0; i < 20; i++) {
                var query = a.prepareStatement(SELECT);
                var one = query.executeQuery();
                var two = query.executeQuery();
                check(one.isClosed() && two.next());
                query.close();
                query.close();
                check(two.isClosed());
                error(null, query::execute);
            }
        }
        cancel(a, b);
        var writer = a.createStatement();
        check(writer.executeUpdate("delete from app.t where id=1") == 1);
        var pending = writer.executeQuery(SELECT);
        a.close();
        a.close();
        check(a.isClosed() && writer.isClosed() && pending.isClosed());
        try (var s = b.createStatement()) {
            check(s.executeUpdate("delete from app.t where id=1") == 1);
            s.execute(DROP);
        }
    }

    static void scenarios(Connection a, Connection b) throws Exception {
        check(a.getAutoCommit() && b.getAutoCommit());
        schemaAndTypes(a);
        a.setAutoCommit(false);
        b.setAutoCommit(false);
        numericTargets(a);
        lifecycle(a, b);
        snapshots(a, b);
        additional(a, b);
    }

    static void run(int port) throws Exception {
        String url = URL + port;
        var driver = DriverManager.getDriver(url);
        check(driver.getClass().getName().equals("org.altoradb.jdbc.AltoraDriver"));
        for (String invalid : List.of(URL + "0", URL + "65536", url + "?user=ALTORA", url + "/",
                "jdbc:altoradb://192.0.2.1:123", "jdbc:altoradb://localhost:123", "jdbc:other:123")) {
            check(!driver.acceptsURL(invalid) && driver.connect(invalid, null) == null);
        }
        error("0A000", () -> DriverManager.getConnection(url, "OTHER", ""));
        try (var a = DriverManager.getConnection(url); var b = DriverManager.getConnection(url, "ALTORA", "")) {
            scenarios(a, b);
        }
        System.out.println("OK JDBC T-007, два соединения, снимки, автофиксация, закрытие и отмена");
    }
}
