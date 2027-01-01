package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.nio.file.Files;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Схема журнала из examples/requests. Таблица статусов живёт только в базе теста. */
final class RequestJoinServerTest {
    private record Row(long id, BigDecimal amount, LocalDateTime due, String status) {}

    private static final LocalDateTime LEAP = LocalDateTime.of(2028, 2, 29, 23, 59, 59);
    private static final Row FIRST = new Row(1, new BigDecimal("120.20"), LEAP, "NEW");
    private static final Row MISSING = new Row(2, new BigDecimal("120.24"), LEAP.minusSeconds(1), null);
    private static final Row LAST = new Row(3, new BigDecimal("121.00"), LEAP.plusSeconds(1), "DONE");
    private static final Row TIED = new Row(4, new BigDecimal("120.21"), LEAP, "WAIT");
    private static final Row EARLY = new Row(TIED.id, TIED.amount, LEAP.minusSeconds(2), TIED.status);
    private static final List<Row> INITIAL = List.of(MISSING, FIRST, TIED, LAST);
    private static final List<Row> COMMITTED = List.of(EARLY, MISSING, FIRST, LAST);
    private static final String BY_DUE = " order by requests.due, requests.id";
    private static final String JOIN = "select requests.id,requests.amount,requests.due,statuses.status "
            + "from app.requests %s app.statuses on requests.id=statuses.request_id";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неожиданный результат соединения заявок со статусами");
    }

    private static void seed(int port) throws SQLException {
        try (var c = connect(port, 11, 1536); var s = c.createStatement()) {
            s.execute("create table app.requests(id number primary key, "
                    + "amount number(12,2) not null, due date not null)");
            s.execute("create table app.statuses(request_id number primary key, status varchar2(12) not null)");
            s.execute("create table app.targets(id number primary key, price number(8,2), moment date)");
            c.setAutoCommit(false);
            // Один ориентир соответствует разным заявкам по сумме и времени.
            try (var t = c.prepareStatement("insert into app.targets values (?,?,?)")) {
                t.setLong(1, 1);
                t.setBigDecimal(2, FIRST.amount);
                t.setObject(3, LEAP.plusSeconds(1));
                check(t.executeUpdate() == 1);
            }
            try (var add = c.prepareStatement("insert into app.requests values (?,?,?)")) {
                for (var row : List.of(FIRST, LAST, TIED, MISSING)) {
                    add.setLong(1, row.id);
                    add.setBigDecimal(2, row.amount);
                    add.setObject(3, row.due);
                    check(add.executeUpdate() == 1);
                }
            }
            check(s.executeUpdate("insert into app.statuses values (4,'WAIT')") == 1);
            check(s.executeUpdate("insert into app.statuses values (3,'DONE')") == 1);
            check(s.executeUpdate("insert into app.statuses values (1,'NEW')") == 1);
            c.commit();
        }
    }

    private static void describe(ResultSetMetaData md, boolean outer) throws SQLException {
        check(md != null && md.getColumnCount() == 4);
        var names = List.of("ID", "AMOUNT", "DUE", "STATUS");
        for (int i = 1; i <= 4; i++) {
            check(names.get(i - 1).equals(md.getColumnName(i)) && names.get(i - 1).equals(md.getColumnLabel(i)));
            check(md.isNullable(i) == (outer && i == 4 ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls));
        }
        check(md.getColumnType(1) == Types.NUMERIC && md.getPrecision(1) == 19 && md.getScale(1) == 0);
        check(md.getColumnType(2) == Types.NUMERIC && md.getPrecision(2) == 12 && md.getScale(2) == 2);
        check(md.getColumnType(3) == Types.TIMESTAMP && md.getPrecision(3) == 19 && md.getScale(3) == 0);
        check(md.getColumnType(4) == Types.VARCHAR && md.getPrecision(4) == 12 && md.getScale(4) == 0);
        check("NUMBER".equals(md.getColumnTypeName(1)) && "NUMBER".equals(md.getColumnTypeName(2)));
        check("DATE".equals(md.getColumnTypeName(3)) && "VARCHAR2".equals(md.getColumnTypeName(4)));
        check(BigDecimal.class.getName().equals(md.getColumnClassName(1)));
        check(BigDecimal.class.getName().equals(md.getColumnClassName(2)));
        check(LocalDateTime.class.getName().equals(md.getColumnClassName(3)));
        check(String.class.getName().equals(md.getColumnClassName(4)));
    }

    private static void match(Connection c, String key, long id) throws SQLException {
        try (var q = c.prepareStatement("select requests.id from app.requests join app.targets on " + key);
             var rows = q.executeQuery()) {
            check(rows.next() && rows.getLong(1) == id && !rows.next());
        }
    }

    private static void read(int port, Connection c, boolean reopened) throws SQLException {
        match(c, "requests.amount=targets.price", 1);
        match(c, "targets.moment=requests.due", 3);
        // Заявка без статуса должна сохраниться в журнале и отсутствовать в INNER JOIN.
        try (var s = c.createStatement(); var ids = s.executeQuery("select id from app.requests order by id")) {
            for (long id = 1; id <= 4; id++) check(ids.next() && ids.getLong(1) == id);
            check(!ids.next());
        }
        String left = JOIN.formatted("left outer join");
        String inner = JOIN.formatted("join");
        try (var journal = c.prepareStatement(left + BY_DUE);
             var matched = c.prepareStatement(inner + BY_DUE)) {
            if (!reopened) snapshot(port, journal, matched);
            ordered(journal, true, COMMITTED, () -> {});
            ordered(matched, false, List.of(EARLY, FIRST, LAST), () -> {});
        }
        String byAmount = " order by requests.amount desc";
        try (var journal = c.prepareStatement(left + byAmount);
             var matched = c.prepareStatement(inner + byAmount)) {
            ordered(journal, true, List.of(LAST, MISSING, EARLY, FIRST), () -> {});
            ordered(matched, false, List.of(LAST, EARLY, FIRST), () -> {});
        }
        unordered(c, left, true, COMMITTED);
        unordered(c, inner, false, List.of(EARLY, FIRST, LAST));
    }

    private static Row row(ResultSet rows) throws SQLException {
        String status = rows.getString("STATUS");
        check(rows.wasNull() == (status == null));
        long id = rows.getLong("ID");
        check(!rows.wasNull());
        var amount = rows.getBigDecimal("AMOUNT");
        check(!rows.wasNull());
        var due = rows.getObject("DUE", LocalDateTime.class);
        check(!rows.wasNull());
        return new Row(id, amount, due, status);
    }

    private static void unordered(Connection c, String sql, boolean outer, List<Row> expected) throws SQLException {
        try (var q = c.prepareStatement(sql)) {
            describe(q.getMetaData(), outer);
            q.setFetchSize(1);
            try (var rows = q.executeQuery()) {
                describe(rows.getMetaData(), outer);
                var actual = new ArrayList<Row>();
                while (rows.next()) actual.add(row(rows));
                check(actual.size() == expected.size() && actual.containsAll(expected));
            }
        }
    }

    @FunctionalInterface
    private interface Change {
        void apply() throws SQLException;
    }

    private static void ordered(PreparedStatement q, boolean outer, List<Row> expected, Change afterFirst)
            throws SQLException {
        describe(q.getMetaData(), outer);
        q.setFetchSize(1);
        try (var rows = q.executeQuery()) {
            describe(rows.getMetaData(), outer);
            check(rows.getFetchSize() == 1);
            for (int i = 0; i < expected.size(); i++) {
                check(rows.next() && expected.get(i).equals(row(rows)));
                if (i == 0) afterFirst.apply();
            }
            check(!rows.next());
        }
    }

    private static void changeDue(PreparedStatement update, Row target) throws SQLException {
        update.setObject(1, target.due);
        update.setLong(2, target.id);
        check(update.executeUpdate() == 1);
    }

    private static void snapshot(int port, PreparedStatement journal, PreparedStatement matched) throws SQLException {
        // В v8 DATE доступен только на чтение и в константах. Параметр передаём через v9.
        try (var writer = connect(port, 9);
             var update = writer.prepareStatement("update app.requests set due=? where id=?");
             var own = writer.prepareStatement(JOIN.formatted("left outer join") + BY_DUE)) {
            writer.setAutoCommit(false);
            changeDue(update, TIED);
            writer.commit();
            ordered(journal, true, INITIAL, () -> {
                changeDue(update, EARLY);
                ordered(own, true, COMMITTED, () -> {});
                ordered(matched, false, List.of(FIRST, TIED, LAST), () -> {});
                writer.commit();
            });
            ordered(journal, true, COMMITTED, () -> {
                changeDue(update, TIED);
                ordered(own, true, INITIAL, () -> {});
                ordered(matched, false, List.of(EARLY, FIRST, LAST), () -> {});
                writer.rollback();
            });
        }
    }

    private static void verify(int port, boolean reopened) throws SQLException {
        V8ServerTest.reject(port, "6");
        V8ServerTest.reject(port, "7");
        for (int version = 8; version <= 10; version++) {
            try (var c = connect(port, version)) {
                read(port, c, reopened);
            }
        }
        for (int mask : new int[]{0, 512, 1024, 1536}) {
            try (var c = connect(port, 11, mask)) {
                read(port, c, reopened);
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("request-join-");
        try {
            String db = root.resolve("journal").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db), port -> {
                seed(port);
                verify(port, false);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db),
                    port -> verify(port, true));
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v8–v11, суммы, сроки и статусы заявок до и после открытия базы");
    }
}
