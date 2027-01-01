package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.nio.file.Files;
import java.sql.Connection;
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
    private static final List<Row> EXPECTED = List.of(
            new Row(1, new BigDecimal("120.20"), LEAP, "NEW"),
            new Row(3, new BigDecimal("121.00"), LEAP.plusSeconds(1), "DONE"));
    private static final List<Row> WITH_MISSING = List.of(EXPECTED.get(0),
            new Row(2, new BigDecimal("120.24"), LEAP.minusSeconds(1), null), EXPECTED.get(1));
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
                t.setBigDecimal(2, EXPECTED.get(0).amount);
                t.setObject(3, LEAP.plusSeconds(1));
                check(t.executeUpdate() == 1);
            }
            try (var add = c.prepareStatement("insert into app.requests values (?,?,?)")) {
                for (var row : EXPECTED) {
                    add.setLong(1, row.id);
                    add.setBigDecimal(2, row.amount);
                    add.setObject(3, row.due);
                    check(add.executeUpdate() == 1);
                }
                add.setLong(1, 2);
                add.setBigDecimal(2, new BigDecimal("120.24"));
                add.setObject(3, LEAP.minusSeconds(1));
                check(add.executeUpdate() == 1);
            }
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

    private static void read(Connection c) throws SQLException {
        match(c, "requests.amount=targets.price", 1);
        match(c, "targets.moment=requests.due", 3);
        // Заявка без статуса должна сохраниться в журнале и отсутствовать в INNER JOIN.
        try (var s = c.createStatement(); var ids = s.executeQuery("select id from app.requests order by id")) {
            for (long id = 1; id <= 3; id++) check(ids.next() && ids.getLong(1) == id);
            check(!ids.next());
        }
        readStatuses(c, false);
        readStatuses(c, true);
    }

    private static void readStatuses(Connection c, boolean outer) throws SQLException {
        try (var q = c.prepareStatement(JOIN.formatted(outer ? "left outer join" : "join"))) {
            describe(q.getMetaData(), outer);
            q.setFetchSize(1);
            var actual = new ArrayList<Row>();
            try (var rows = q.executeQuery()) {
                describe(rows.getMetaData(), outer);
                while (rows.next()) {
                    String status = rows.getString("STATUS");
                    check(rows.wasNull() == (status == null));
                    long id = rows.getLong("ID");
                    check(!rows.wasNull());
                    var amount = rows.getBigDecimal("AMOUNT");
                    check(!rows.wasNull());
                    var due = rows.getObject("DUE", LocalDateTime.class);
                    check(!rows.wasNull());
                    actual.add(new Row(id, amount, due, status));
                }
            }
            actual.sort(Comparator.comparingLong(Row::id));
            check((outer ? WITH_MISSING : EXPECTED).equals(actual));
        }
    }

    private static void verify(int port) throws SQLException {
        V8ServerTest.reject(port, "6");
        V8ServerTest.reject(port, "7");
        for (int version = 8; version <= 10; version++) {
            try (var c = connect(port, version)) {
                read(c);
            }
        }
        for (int mask : new int[]{0, 512, 1024, 1536}) {
            try (var c = connect(port, 11, mask)) {
                read(c);
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("request-join-");
        try {
            String db = root.resolve("journal").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db), port -> {
                seed(port);
                verify(port);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db),
                    RequestJoinServerTest::verify);
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v8–v11, суммы, сроки и статусы заявок до и после открытия базы");
    }
}
