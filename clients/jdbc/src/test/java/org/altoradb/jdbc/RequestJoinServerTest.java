package org.altoradb.jdbc;

import org.altoradb.jdbc.JoinServerTest.Change;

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
import java.util.Objects;

import static org.altoradb.jdbc.JoinServerTest.readIds;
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

    private static final String LABELS = "select requests.id,requests.amount,requests.due,labels.status,"
            + "labels.request_id from app.requests %s app.labels on labels.request_id=requests.id where %s" + BY_DUE;
    private static final String BY_KEY = LABELS.formatted("left outer join", "labels.request_id is null");
    private static final String BY_NAME = LABELS.formatted("left outer join", "labels.status is null");
    private static final String ADD_LABEL = "insert into app.labels values (?,?)";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неожиданный результат соединения заявок со статусами");
    }

    private static void seed(int port) throws SQLException {
        try (var c = connect(port, 11, 1536); var s = c.createStatement()) {
            s.execute("create table app.requests(id number primary key, "
                    + "amount number(12,2) not null, due date not null)");
            s.execute("create table app.statuses(request_id number primary key, status varchar2(12) not null)");
            s.execute("create table app.targets(id number primary key, price number(8,2), moment date)");
            s.execute("create table app.labels(request_id number primary key, status varchar2(12))");
            c.setAutoCommit(false);
            try (var empty = c.prepareStatement(BY_KEY)) {
                labels(empty, true, List.of(), () -> {});
            }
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
            try (var empty = c.prepareStatement(LABELS.formatted("inner join", "labels.status is null"));
                 var add = c.prepareStatement(ADD_LABEL)) {
                labels(empty, false, List.of(), () -> {});
                addLabel(add, FIRST.id, null);
                addLabel(add, MISSING.id, "OLD");
                addLabel(add, LAST.id, LAST.status);
            }
            c.commit();
        }
    }

    private static void describe(ResultSetMetaData md, boolean outer) throws SQLException {
        describe(md, outer, false);
    }

    private static void describe(ResultSetMetaData md, boolean outer, boolean labels) throws SQLException {
        int count = labels ? 5 : 4;
        check(md != null && md.getColumnCount() == count);
        var names = List.of("ID", "AMOUNT", "DUE", "STATUS", "REQUEST_ID");
        for (int i = 1; i <= count; i++) {
            check(names.get(i - 1).equals(md.getColumnName(i)) && names.get(i - 1).equals(md.getColumnLabel(i)));
            boolean nullable = (i == 4 && (labels || outer)) || (i == 5 && outer);
            check(md.isNullable(i) == (nullable ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls));
        }
        if (labels) {
            check(md.getColumnType(5) == Types.NUMERIC && md.getPrecision(5) == 19 && md.getScale(5) == 0);
            check("NUMBER".equals(md.getColumnTypeName(5)) && BigDecimal.class.getName().equals(md.getColumnClassName(5)));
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
        checkLabels(port, c, reopened);
        labelTotals(c);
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

    private record Label(Row row, Long key) {
        Label(Row request, Long key, String status) {
            this(new Row(request.id, request.amount, request.due, status), key);
        }
    }

    private static void addLabel(PreparedStatement add, long id, String status) throws SQLException {
        add.setLong(1, id);
        if (status == null) add.setNull(2, Types.VARCHAR);
        else add.setString(2, status);
        check(add.executeUpdate() == 1);
    }

    private static void labels(PreparedStatement q, boolean outer, List<Label> expected, Change afterFirst)
            throws SQLException {
        describe(q.getMetaData(), outer, true);
        q.setFetchSize(1);
        try (var rows = q.executeQuery()) {
            describe(rows.getMetaData(), outer, true);
            check(rows.getFetchSize() == 1);
            for (int i = 0; i < expected.size(); i++) {
                var label = expected.get(i);
                check(rows.next() && label.row.equals(row(rows)));
                long key = rows.getLong("REQUEST_ID");
                check(rows.wasNull() == (label.key == null));
                check(key == (label.key == null ? 0 : label.key));
                if (i == 0) afterFirst.apply();
            }
            check(!rows.next());
        }
    }

    private static void checkLabels(int port, Connection c, boolean reopened) throws SQLException {
        // Срок уже изменён в snapshot. Отсутствующая правая строка и совпадение
        // с пустым названием различаются по ключу из пятого столбца.
        var absent = new Label(EARLY, null, null);
        var pending = new Label(MISSING, null);
        var unnamed = new Label(FIRST, FIRST.id, null);
        var ready = new Label(MISSING, MISSING.id, "READY");
        var done = new Label(LAST, LAST.id);
        try (var byKey = c.prepareStatement(BY_KEY);
             var byName = c.prepareStatement(BY_NAME);
             var inner = c.prepareStatement(LABELS.formatted("inner join", "labels.status is null"));
             var empty = c.prepareStatement(LABELS.formatted("inner join", "labels.request_id is null"));
             var named = c.prepareStatement(LABELS.formatted("left join", "labels.status is not null"))) {
            if (!reopened) {
                try (var writer = connect(port, 8);
                     var remove = writer.prepareStatement("delete from app.labels where request_id=2");
                     var add = writer.prepareStatement(ADD_LABEL);
                     var own = writer.prepareStatement(BY_KEY)) {
                    writer.setAutoCommit(false);
                    check(remove.executeUpdate() == 1);
                    writer.commit();
                    labels(byKey, true, List.of(absent, pending), () -> {
                        addLabel(add, MISSING.id, ready.row.status);
                        labels(own, true, List.of(absent), () -> {});
                        labels(byName, true, List.of(absent, pending, unnamed), () -> {});
                        writer.commit();
                    });
                    labels(byKey, true, List.of(absent), () -> {});
                    labels(byName, true, List.of(absent, unnamed), () -> {
                        addLabel(add, EARLY.id, EARLY.status);
                        labels(own, true, List.of(), () -> {});
                        labels(byKey, true, List.of(absent), () -> {});
                        writer.rollback();
                    });
                }
            }
            labels(byKey, true, List.of(absent), () -> {});
            labels(byName, true, List.of(absent, unnamed), () -> {});
            labels(inner, false, List.of(unnamed), () -> {});
            labels(empty, false, List.of(), () -> {});
            labels(named, true, List.of(ready, done), () -> {});
        }
    }

    private static final String TOTALS = "select count(*),sum(requests.amount) from app.requests ";
    private static final String MISSING_TOTALS = TOTALS + "left join app.statuses "
            + "on requests.id=statuses.request_id where statuses.request_id is null";
    private static final String ADD_STATUS = "insert into app.statuses values (?,?)";

    private static void describeTotal(ResultSetMetaData md, boolean sumFirst) throws SQLException {
        check(md != null && md.getColumnCount() == 2);
        describeMetrics(md, sumFirst, 0);
    }

    private static void describeMetrics(ResultSetMetaData md, boolean sumFirst, int offset) throws SQLException {
        var names = sumFirst ? List.of("TOTAL", "N") : List.of("COUNT", "SUM");
        for (int metric = 1; metric <= 2; metric++) {
            int i = metric + offset;
            boolean sum = metric == (sumFirst ? 1 : 2);
            String name = names.get(metric - 1);
            check(name.equals(md.getColumnName(i)) && name.equals(md.getColumnLabel(i)));
            check(md.getColumnType(i) == Types.NUMERIC && "NUMBER".equals(md.getColumnTypeName(i)));
            check(BigDecimal.class.getName().equals(md.getColumnClassName(i)));
            check(md.getPrecision(i) == (sum ? 38 : 19) && md.getScale(i) == (sum ? 2 : 0));
            check(md.isNullable(i) == (sum ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls));
        }
    }

    private static void readTotal(PreparedStatement q, long count, BigDecimal amount, boolean sumFirst,
                                  Change beforeFetch) throws SQLException {
        describeTotal(q.getMetaData(), sumFirst);
        q.setFetchSize(1);
        try (var rows = q.executeQuery()) {
            beforeFetch.apply();
            describeTotal(rows.getMetaData(), sumFirst);
            check(rows.getFetchSize() == 1 && rows.next());
            check(BigDecimal.valueOf(count).equals(rows.getBigDecimal(sumFirst ? 2 : 1)) && !rows.wasNull());
            check(Objects.equals(amount, rows.getBigDecimal(sumFirst ? "TOTAL" : "SUM")));
            check(rows.wasNull() == (amount == null));
            check(rows.getLong(sumFirst ? "N" : "COUNT") == count && !rows.wasNull());
            check(Objects.equals(amount, rows.getBigDecimal(sumFirst ? 1 : 2)));
            check(rows.wasNull() == (amount == null));
            check(!rows.next() && !rows.next());
        }
    }

    private static void total(PreparedStatement q, long count, BigDecimal amount) throws SQLException {
        readTotal(q, count, amount, false, () -> {});
    }

    private static void labelTotals(Connection c) throws SQLException {
        String left = TOTALS + "left outer join app.labels on labels.request_id=requests.id where ";
        String reverse = "select sum(requests.amount) as total,count(*) as n "
                + "from app.labels inner join app.requests on labels.request_id=requests.id";
        try (var byKey = c.prepareStatement(left + "labels.request_id is null");
             var byName = c.prepareStatement(left + "labels.status is null");
             var matched = c.prepareStatement(reverse)) {
            total(byKey, 1, EARLY.amount);
            // К отсутствующей метке добавляется совпадение с пустым названием.
            total(byName, 2, new BigDecimal("240.41"));
            readTotal(matched, 3, new BigDecimal("361.44"), true, () -> {});
        }
    }

    private static void checkTotals(int port, Connection reader, boolean reopened) throws SQLException {
        // Проверяем и совпадения: утрата журнала тоже дала бы ноль пропусков.
        String inner = TOTALS + "inner join app.statuses on requests.id=statuses.request_id";
        try (var matched = reader.prepareStatement(inner);
             var plan = reader.prepareStatement(MISSING_TOTALS)) {
            total(matched, 4, new BigDecimal("481.65"));
            total(plan, 0, null);
            if (reopened) return;
            try (var writer = connect(port, 8);
                 var remove = writer.prepareStatement("delete from app.statuses where request_id=2");
                 var add = writer.prepareStatement(ADD_STATUS);
                 var own = writer.prepareStatement(MISSING_TOTALS)) {
                writer.setAutoCommit(false);
                check(remove.executeUpdate() == 1);
                writer.commit();
                // Второй сеанс фиксирует статус после executeQuery и до первого next.
                readTotal(plan, 1, MISSING.amount, false, () -> {
                    addLabel(add, MISSING.id, "READY");
                    total(own, 0, null);
                    writer.commit();
                });
                total(plan, 0, null);

                check(remove.executeUpdate() == 1);
                total(own, 1, MISSING.amount);
                total(plan, 0, null);
                writer.rollback();
                total(own, 0, null);
                total(plan, 0, null);
            }
        }
    }

    @FunctionalInterface
    private interface Profile {
        void verify(int port, Connection reader, boolean reopened) throws SQLException;
    }

    private static void verify(int port, boolean reopened, Profile profile) throws SQLException {
        typedReaders(port, (reader, dates) -> profile.verify(port, reader, reopened));
    }

    @FunctionalInterface
    private interface TypedReader {
        void verify(Connection reader, boolean dates) throws SQLException;
    }

    private static void typedReaders(int port, TypedReader profile) throws SQLException {
        V8ServerTest.reject(port, "6");
        V8ServerTest.reject(port, "7");
        for (int version = 8; version <= 10; version++) {
            try (var c = connect(port, version)) {
                profile.verify(c, false);
            }
        }
        for (int mask : new int[]{0, 512, 1024, 1536}) {
            try (var c = connect(port, 11, mask)) {
                profile.verify(c, (mask & 0x200) != 0);
            }
        }
    }

    private static final LocalDateTime MIDNIGHT = LocalDateTime.of(2024, 3, 1, 0, 0);
    private static final Row BEFORE = new Row(3, new BigDecimal("10.25"), MIDNIGHT.minusSeconds(1), null);
    private static final Row AT = new Row(2, new BigDecimal("2.75"), MIDNIGHT, null);
    private static final Row AFTER = new Row(1, new BigDecimal("5.00"), MIDNIGHT.plusSeconds(1), null);
    private static final Row MOVED = new Row(AFTER.id, AFTER.amount, MIDNIGHT, null);
    private static final List<Row> DUE = List.of(BEFORE, AT);
    private static final List<Row> DUE_AFTER_COMMIT = List.of(BEFORE, MOVED, AT);
    private static final String CUTOFF = "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";
    private static final String DUE_FILTER = " from app.requests left join app.labels on requests.id=labels.request_id"
            + " where requests.due <= %s and labels.request_id is null";
    private static final String DUE_LIST = "select requests.id,requests.amount,requests.due" + DUE_FILTER + BY_DUE;
    private static final String DUE_SUMMARY = "select count(*),sum(requests.amount)" + DUE_FILTER;

    private static void seedDeadlines(int port) throws SQLException {
        try (var c = connect(port, 11, 1536); var s = c.createStatement()) {
            s.execute("create table app.requests(id number primary key, amount number(12,2) not null, due date not null)");
            s.execute("create table app.labels(request_id number primary key, status varchar2(12))");
            c.setAutoCommit(false);
            try (var add = c.prepareStatement("insert into app.requests values (?,?,?)");
                 var label = c.prepareStatement(ADD_LABEL)) {
                var namedKey = new Row(4, new BigDecimal("1.00"), BEFORE.due, null);
                for (var row : List.of(AT, AFTER, BEFORE, namedKey)) {
                    add.setLong(1, row.id);
                    add.setBigDecimal(2, row.amount);
                    add.setObject(3, row.due);
                    check(add.executeUpdate() == 1);
                }
                // Запись с пустым названием не означает отсутствия статуса.
                addLabel(label, namedKey.id, null);
            }
            c.commit();
        }
    }

    private static void dueRows(PreparedStatement list, PreparedStatement summary, List<Row> expected,
                                Change beforeFetch) throws SQLException {
        list.setFetchSize(1);
        var sum = expected.stream().map(Row::amount).reduce(BigDecimal::add).orElse(null);
        try (var rows = list.executeQuery()) {
            // Оба курсора открыты до изменения срока, оба читаем после фиксации.
            readTotal(summary, expected.size(), sum, false, beforeFetch);
            check(rows.getFetchSize() == 1 && rows.getMetaData().getColumnCount() == 3);
            for (var row : expected) {
                check(rows.next() && rows.getLong("ID") == row.id && !rows.wasNull());
                var amount = rows.getBigDecimal("AMOUNT");
                check(!rows.wasNull() && row.amount.equals(amount) && amount.scale() == 2);
                check(row.due.equals(rows.getObject("DUE", LocalDateTime.class)) && !rows.wasNull());
            }
            check(!rows.next());
        }
    }

    private static void deadlineSnapshot(int port, PreparedStatement list, PreparedStatement summary)
            throws SQLException {
        try (var writer = connect(port, 9);
             var update = writer.prepareStatement("update app.requests set due=? where id=?");
             var ownList = writer.prepareStatement(DUE_LIST.formatted(CUTOFF));
             var ownSummary = writer.prepareStatement(DUE_SUMMARY.formatted(CUTOFF))) {
            writer.setAutoCommit(false);
            dueRows(list, summary, DUE, () -> {
                changeDue(update, MOVED);
                dueRows(ownList, ownSummary, DUE_AFTER_COMMIT, () -> {});
                writer.commit();
            });
            dueRows(list, summary, DUE_AFTER_COMMIT, () -> {});
            changeDue(update, AFTER);
            dueRows(ownList, ownSummary, DUE, () -> {});
            dueRows(list, summary, DUE_AFTER_COMMIT, () -> {});
            writer.rollback();
            dueRows(ownList, ownSummary, DUE_AFTER_COMMIT, () -> {});
            dueRows(list, summary, DUE_AFTER_COMMIT, () -> {});
        }
    }

    private static void deadlineProfiles(int port, boolean reopened) throws SQLException {
        typedReaders(port, (reader, dates) -> {
            reader.setAutoCommit(false);
            if (!reopened) {
                // Перед каждым профилем возвращаем исходное состояние.
                try (var update = reader.prepareStatement("update app.requests set due="
                        + "to_date('2024-03-01 00:00:01','YYYY-MM-DD HH24:MI:SS') where id=1")) {
                    check(update.executeUpdate() == 1);
                    reader.commit();
                }
            }
            var expected = reopened ? DUE_AFTER_COMMIT : DUE;
            try (var list = reader.prepareStatement(DUE_LIST.formatted(CUTOFF));
                 var summary = reader.prepareStatement(DUE_SUMMARY.formatted(CUTOFF))) {
                dueRows(list, summary, expected, () -> {});
                if (!dates) {
                    JoinServerTest.rejectPrepare(reader, DUE_LIST.formatted("?"), "TYPE_MISMATCH");
                    JoinServerTest.rejectPrepare(reader, DUE_SUMMARY.formatted("?"), "TYPE_MISMATCH");
                    if (!reopened) deadlineSnapshot(port, list, summary);
                    return;
                }
            }
            try (var list = reader.prepareStatement(DUE_LIST.formatted("?"));
                 var summary = reader.prepareStatement(DUE_SUMMARY.formatted("?"))) {
                list.setObject(1, BEFORE.due);
                summary.setObject(1, BEFORE.due);
                dueRows(list, summary, List.of(BEFORE), () -> {});
                list.setNull(1, Types.TIMESTAMP);
                summary.setNull(1, Types.TIMESTAMP);
                dueRows(list, summary, List.of(), () -> {});
                list.setObject(1, MIDNIGHT);
                summary.setObject(1, MIDNIGHT);
                dueRows(list, summary, expected, () -> {});
                if (!reopened) deadlineSnapshot(port, list, summary);
            }
        });
    }

    private static final String ADD_REVIEW = "insert into app.reviews values (?,?,?)";
    private static final String REVIEW_LIMIT = "to_date('2028-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";

    private static void addReview(PreparedStatement add, int id, Integer request, LocalDateTime date)
            throws SQLException {
        add.setInt(1, id);
        if (request == null) add.setNull(2, Types.NUMERIC);
        else add.setInt(2, request);
        if (date == null) add.setNull(3, Types.TIMESTAMP);
        else add.setObject(3, date);
        check(add.executeUpdate() == 1);
    }

    private static void seedReviews(int port) throws SQLException {
        try (var c = connect(port, 9); var ddl = c.createStatement()) {
            ddl.execute("create table app.requests(id number primary key)");
            ddl.execute("create table app.reviews(id number primary key,request_id number,checked_at date)");
            c.setAutoCommit(false);
            try (var request = c.prepareStatement("insert into app.requests values (?)");
                 var review = c.prepareStatement(ADD_REVIEW)) {
                for (int id : List.of(4, 1, 3, 2)) {
                    request.setInt(1, id);
                    check(request.executeUpdate() == 1);
                }
                addReview(review, 1, 1, LEAP.minusSeconds(1));
                addReview(review, 2, 1, LEAP);
                addReview(review, 3, 2, LEAP.plusSeconds(1));
                addReview(review, 4, 3, null);
                addReview(review, 5, null, LEAP);
                // Перед каждым профилем снимаем последнюю проверку, затем возвращаем между порциями.
                addReview(review, 6, 4, LEAP);
            }
            c.commit();
        }
    }

    private static void reviewSnapshot(int port, PreparedStatement missing) throws SQLException {
        try (var writer = connect(port, 9); var add = writer.prepareStatement(ADD_REVIEW)) {
            writer.setAutoCommit(false);
            readIds(missing, List.of(2, 3, 4), () -> {
                addReview(add, 6, 4, LEAP);
                writer.commit();
            });
            readIds(missing, List.of(2, 3), () -> {});
        }
    }

    private static void reviewProfiles(int port, boolean reopened) throws SQLException {
        typedReaders(port, (reader, dates) -> {
            reader.setAutoCommit(false);
            if (!reopened) {
                try (var remove = reader.prepareStatement("delete from app.reviews where id=6")) {
                    check(remove.executeUpdate() == 1);
                    reader.commit();
                }
            }
            record Case(boolean negated, List<Integer> any, List<Integer> timely, List<Integer> absent) {}
            var all = List.of(1, 2, 3, 4);
            for (var test : List.of(
                    new Case(false, reopened ? all : List.of(1, 2, 3),
                            reopened ? List.of(1, 4) : List.of(1), List.of()),
                    new Case(true, reopened ? List.of() : List.of(4),
                            reopened ? List.of(2, 3) : List.of(2, 3, 4), all))) {
                String sql = "select r.id from app.requests r where " + (test.negated ? "not " : "")
                        + "exists (select 1 from app.reviews v where v.request_id=r.id%s) order by r.id";
                String bound = sql.formatted(" and v.checked_at <= ?");
                boolean snapshot = !reopened && test.negated;
                try (var any = reader.prepareStatement(sql.formatted(""));
                     var absent = reader.prepareStatement(sql.formatted(" and v.checked_at <= null"));
                     var literal = reader.prepareStatement(sql.formatted(" and v.checked_at <= " + REVIEW_LIMIT))) {
                    readIds(any, test.any, () -> {});
                    readIds(absent, test.absent, () -> {});
                    readIds(literal, test.timely, () -> {});
                    if (!dates) {
                        JoinServerTest.rejectPrepare(reader, bound, "TYPE_MISMATCH");
                        if (snapshot) reviewSnapshot(port, literal);
                        continue;
                    }
                }
                try (var query = reader.prepareStatement(bound)) {
                    query.setObject(1, LEAP.minusSeconds(1));
                    readIds(query, test.negated ? List.of(2, 3, 4) : List.of(1), () -> {});
                    query.setNull(1, Types.TIMESTAMP);
                    readIds(query, test.absent, () -> {});
                    query.setObject(1, LEAP);
                    readIds(query, test.timely, () -> {});
                    if (snapshot) reviewSnapshot(port, query);
                }
            }
        });
    }

    private static final String GROUPS = "select statuses.status,count(*),sum(requests.amount)"
            + " from app.requests left outer join app.statuses on requests.k=statuses.k"
            + " where requests.due <= %s and requests.id is not null group by statuses.status";
    private static final String INNER_GROUPS = "select statuses.status,sum(requests.amount) as total,count(*) as n"
            + " from app.statuses inner join app.requests on requests.k=statuses.k"
            + " where statuses.id is not null and requests.due <= " + CUTOFF + " group by statuses.status";
    private static final String MOVE_STATUS = "update app.statuses set status=? where id=2";

    private record Group(String status, BigDecimal count, BigDecimal amount) {
        Group(String status, long count, String amount) {
            this(status, BigDecimal.valueOf(count), amount == null ? null : new BigDecimal(amount));
        }
    }

    // Две строки с одним ключом. Смена одного статуса переносит обе пары.
    private static final List<Group> INITIAL_GROUPS = List.of(
            new Group("ACCEPT", 4, "26.00"), new Group("REFUSE", 2, "13.00"),
            new Group("HOLD", 1, null), new Group(null, 1, "1.20"));
    private static final List<Group> COMMITTED_GROUPS = List.of(
            new Group("ACCEPT", 2, "13.00"), new Group("REFUSE", 4, "26.00"),
            new Group("HOLD", 1, null), new Group(null, 1, "1.20"));

    private static final String RANKING = " having count(*) >= 2 order by count(*) desc, statuses.status";

    private record GroupCase(String tail, List<Group> initial, List<Group> committed, String from, String to) {
        boolean ordered() {
            return !tail.isEmpty();
        }

        String sql(String cutoff) {
            return GROUPS.formatted(cutoff) + tail;
        }

        void groups(PreparedStatement q, List<Group> expected) throws SQLException {
            readGroups(q, true, expected, ordered(), () -> {});
        }
    }

    private static final GroupCase UNORDERED = new GroupCase("", INITIAL_GROUPS, COMMITTED_GROUPS, "ACCEPT", "REFUSE");
    // У каждой заявки свой ключ. Заявка № 2 переносит 8,50 из REFUSE в HOLD.
    private static final GroupCase RANKED = new GroupCase(RANKING,
            List.of(new Group("WAIT", 4, "19.20"), new Group("REFUSE", 2, "13.25")),
            List.of(new Group("WAIT", 4, "19.20"), new Group("HOLD", 2, "9.45")), "REFUSE", "HOLD");

    private static void seedGroups(int port, boolean ranked) throws SQLException {
        try (var c = connect(port, 11, 1536); var ddl = c.createStatement()) {
            ddl.execute("create table app.requests(id number primary key, k number, amount number(12,2), due date)");
            ddl.execute("create table app.statuses(id number primary key, k number, status varchar2(12) not null)");
            c.setAutoCommit(false);
            try (var request = c.prepareStatement("insert into app.requests values (?,?,?,?)");
                 var add = c.prepareStatement("insert into app.statuses values (?,?,?)")) {
                record Item(int id, int key, BigDecimal amount, LocalDateTime due) {}
                var items = ranked ? List.of(
                        new Item(1, 1, BEFORE.amount, BEFORE.due),
                        new Item(2, 2, new BigDecimal("8.50"), MIDNIGHT),
                        new Item(3, 3, new BigDecimal("0.95"), MIDNIGHT),
                        new Item(4, 4, AT.amount, BEFORE.due),
                        new Item(5, 5, new BigDecimal("1.20"), BEFORE.due),
                        new Item(6, 6, AFTER.amount, MIDNIGHT),
                        new Item(7, 7, new BigDecimal("4.75"), MIDNIGHT))
                        : List.of(new Item(1, 1, BEFORE.amount, BEFORE.due), new Item(2, 1, AT.amount, AT.due),
                        new Item(3, 1, AFTER.amount, AFTER.due), new Item(4, 1, new BigDecimal("8.00"), null),
                        new Item(5, 2, null, MIDNIGHT), new Item(6, 3, new BigDecimal("1.20"), MIDNIGHT));
                for (var item : items) {
                    request.setLong(1, item.id);
                    request.setLong(2, item.key);
                    if (item.amount == null) request.setNull(3, Types.NUMERIC);
                    else request.setBigDecimal(3, item.amount);
                    if (item.due == null) request.setNull(4, Types.TIMESTAMP);
                    else request.setObject(4, item.due);
                    check(request.executeUpdate() == 1);
                }
                record Status(int id, int key, String name) {}
                var statuses = ranked ? List.of(
                        new Status(1, 1, "WAIT"), new Status(2, 2, "REFUSE"), new Status(3, 3, "HOLD"),
                        new Status(4, 4, "WAIT"), new Status(5, 5, "WAIT"), new Status(6, 6, "WAIT"),
                        new Status(7, 7, "REFUSE"))
                        : List.of(new Status(1, 1, "ACCEPT"), new Status(2, 1, "ACCEPT"),
                        new Status(3, 1, "REFUSE"), new Status(4, 2, "HOLD"));
                for (var status : statuses) {
                    add.setLong(1, status.id);
                    add.setLong(2, status.key);
                    add.setString(3, status.name);
                    check(add.executeUpdate() == 1);
                }
            }
            c.commit();
        }
    }

    private static void describeGroups(ResultSetMetaData md, boolean outer, String key) throws SQLException {
        check(md != null && md.getColumnCount() == 3);
        check(key.equals(md.getColumnName(1)) && key.equals(md.getColumnLabel(1)));
        check(md.getColumnType(1) == Types.VARCHAR && "VARCHAR2".equals(md.getColumnTypeName(1)));
        check(String.class.getName().equals(md.getColumnClassName(1)));
        check(md.getPrecision(1) == 12 && md.getScale(1) == 0);
        check(md.isNullable(1) == (outer ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls));
        describeMetrics(md, !outer, 1);
    }

    private static void readGroups(PreparedStatement q, boolean outer, List<Group> expected, boolean ordered,
                                   Change afterFirst) throws SQLException {
        readGroups(q, "STATUS", outer, expected, ordered, afterFirst);
    }

    private static void readGroups(PreparedStatement q, String key, boolean outer, List<Group> expected,
                                   boolean ordered, Change afterFirst) throws SQLException {
        describeGroups(q.getMetaData(), outer, key);
        q.setFetchSize(1);
        try (var rows = q.executeQuery()) {
            describeGroups(rows.getMetaData(), outer, key);
            check(rows.getFetchSize() == 1);
            var remaining = new ArrayList<>(expected);
            while (rows.next()) {
                String value = rows.getString(key);
                check(rows.wasNull() == (value == null));
                var count = rows.getBigDecimal(outer ? "COUNT" : "N");
                check(!rows.wasNull() && count != null && count.scale() == 0);
                var amount = rows.getBigDecimal(outer ? "SUM" : "TOTAL");
                check(rows.wasNull() == (amount == null) && (amount == null || amount.scale() == 2));
                var actual = new Group(value, count, amount);
                if (ordered) check(!remaining.isEmpty() && remaining.remove(0).equals(actual));
                else check(remaining.remove(actual));
                if (remaining.size() == expected.size() - 1) afterFirst.apply();
            }
            check(remaining.isEmpty() && !rows.next());
        }
    }

    private static void checkGroupOrder(Connection reader, List<Group> expected, boolean reopened) throws SQLException {
        var accept = expected.get(0);
        var refuse = expected.get(1);
        var hold = expected.get(2);
        var missing = expected.get(3);
        var first = reopened ? refuse : accept;
        var second = reopened ? accept : refuse;
        record Order(String tail, List<Group> rows) {}
        for (var order : List.of(
                new Order(" order by count(*) desc, statuses.status", List.of(first, second, hold, missing)),
                new Order(" order by count(*) asc, statuses.status desc", List.of(missing, hold, second, first)),
                new Order(" order by statuses.status", List.of(accept, hold, refuse, missing)),
                new Order(" order by statuses.status desc", List.of(missing, refuse, hold, accept)),
                new Order(" having count(*) >= 5 order by count(*)", List.of()))) {
            try (var q = reader.prepareStatement(GROUPS.formatted(CUTOFF) + order.tail)) {
                readGroups(q, true, order.rows, true, () -> {});
            }
        }
        try (var inner = reader.prepareStatement(INNER_GROUPS);
             var ranked = reader.prepareStatement(INNER_GROUPS + RANKING)) {
            readGroups(inner, false, expected.subList(0, 3), false, () -> {});
            readGroups(ranked, false, List.of(first, second), true, () -> {});
        }
    }

    private static void moveStatus(PreparedStatement update, String status) throws SQLException {
        update.setString(1, status);
        check(update.executeUpdate() == 1);
    }

    private static void groupSnapshot(int port, PreparedStatement q, GroupCase test) throws SQLException {
        try (var writer = connect(port, 8);
             var update = writer.prepareStatement(MOVE_STATUS);
             var own = writer.prepareStatement(test.sql(CUTOFF))) {
            writer.setAutoCommit(false);
            readGroups(q, true, test.initial, test.ordered(), () -> {
                moveStatus(update, test.to);
                test.groups(own, test.committed);
                writer.commit();
            });
            test.groups(q, test.committed);
            moveStatus(update, test.from);
            test.groups(own, test.initial);
            test.groups(q, test.committed);
            writer.rollback();
            test.groups(own, test.committed);
            test.groups(q, test.committed);
        }
    }

    private static void groupProfiles(int port, boolean reopened, GroupCase test) throws SQLException {
        typedReaders(port, (reader, dates) -> {
            reader.setAutoCommit(false);
            if (!reopened) {
                try (var update = reader.prepareStatement(MOVE_STATUS)) {
                    moveStatus(update, test.from);
                    reader.commit();
                }
            }
            var expected = reopened ? test.committed : test.initial;
            try (var literal = reader.prepareStatement(test.sql(CUTOFF))) {
                test.groups(literal, expected);
                if (test.ordered()) {
                    var single = reopened ? new Group("REFUSE", 1, "4.75") : new Group("HOLD", 1, "0.95");
                    try (var all = reader.prepareStatement(GROUPS.formatted(CUTOFF) + " order by count(*) desc")) {
                        test.groups(all, List.of(expected.get(0), expected.get(1), single));
                    }
                } else {
                    checkGroupOrder(reader, expected, reopened);
                }
                if (!dates) {
                    JoinServerTest.rejectPrepare(reader, test.sql("?"), "TYPE_MISMATCH");
                    if (!reopened) groupSnapshot(port, literal, test);
                    return;
                }
            }
            try (var bound = reader.prepareStatement(test.sql("?"))) {
                bound.setObject(1, MIDNIGHT);
                test.groups(bound, expected);
                bound.setObject(1, BEFORE.due);
                if (test.ordered()) {
                    test.groups(bound, List.of(new Group("WAIT", 3, "14.20")));
                } else {
                    test.groups(bound, reopened
                            ? List.of(new Group("ACCEPT", 1, "10.25"), new Group("REFUSE", 2, "20.50"))
                            : List.of(new Group("ACCEPT", 2, "20.50"), new Group("REFUSE", 1, "10.25")));
                }
                bound.setNull(1, Types.TIMESTAMP);
                test.groups(bound, List.of());
                bound.setObject(1, MIDNIGHT);
                test.groups(bound, expected);
                if (!reopened) groupSnapshot(port, bound, test);
            }
        });
    }

    private static void seedStaff(int port) throws SQLException {
        try (var c = connect(port, 11, 1536); var ddl = c.createStatement()) {
            ddl.execute("create table app.staff(id number primary key, manager_id number,"
                    + " dept varchar2(12), pay number(12,2), hired date)");
            c.setAutoCommit(false);
            record Employee(int id, Integer manager, String dept, String pay, LocalDateTime hired) {}
            try (var add = c.prepareStatement("insert into app.staff values (?,?,?,?,?)")) {
                for (var row : List.of(
                        new Employee(1, null, "HQ", "10.25", BEFORE.due),
                        new Employee(2, 1, "DEV", "2.75", BEFORE.due),
                        new Employee(3, 1, "OPS", "5.00", MIDNIGHT),
                        new Employee(4, 9, "OPS", "1.20", BEFORE.due),
                        new Employee(5, 1, "DEV", "99.99", AFTER.due),
                        new Employee(6, 2, "OPS", "4.75", BEFORE.due))) {
                    add.setInt(1, row.id);
                    if (row.manager == null) add.setNull(2, Types.NUMERIC);
                    else add.setInt(2, row.manager);
                    add.setString(3, row.dept);
                    add.setBigDecimal(4, new BigDecimal(row.pay));
                    add.setObject(5, row.hired);
                    check(add.executeUpdate() == 1);
                }
            }
            c.commit();
        }
    }

    private static void staffGroups(int port) throws SQLException {
        String sql = "select m.dept,count(*),sum(e.pay) from app.staff e left join app.staff m"
                + " on e.manager_id=m.id where e.hired <= %s group by m.dept"
                + " having count(*) >= 2 order by count(*) desc, m.dept";
        // 1 и 4 дают общую группу NULL. У руководителя 2 лишь один сотрудник.
        var missing = new Group(null, 2, "11.45");
        var expected = List.of(new Group("HQ", 2, "7.75"), missing);
        typedReaders(port, (reader, dates) -> {
            try (var literal = reader.prepareStatement(sql.formatted(CUTOFF))) {
                readGroups(literal, "DEPT", true, expected, true, () -> {});
            }
            if (!dates) {
                JoinServerTest.rejectPrepare(reader, sql.formatted("?"), "TYPE_MISMATCH");
                return;
            }
            try (var bound = reader.prepareStatement(sql.formatted("?"))) {
                bound.setObject(1, MIDNIGHT);
                readGroups(bound, "DEPT", true, expected, true, () -> {});
                bound.setObject(1, BEFORE.due);
                readGroups(bound, "DEPT", true, List.of(missing), true, () -> {});
                bound.setNull(1, Types.TIMESTAMP);
                readGroups(bound, "DEPT", true, List.of(), true, () -> {});
            }
        });
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("request-join-");
        try {
            String staff = root.resolve("staff").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", staff),
                    RequestJoinServerTest::seedStaff);
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", staff),
                    RequestJoinServerTest::staffGroups);

            String db = root.resolve("journal").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db), port -> {
                seed(port);
                verify(port, false, RequestJoinServerTest::read);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db),
                    port -> verify(port, true, RequestJoinServerTest::read));

            String totals = root.resolve("totals").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", totals), port -> {
                seed(port);
                try (var writer = connect(port, 8); var add = writer.prepareStatement(ADD_STATUS)) {
                    writer.setAutoCommit(false);
                    addLabel(add, MISSING.id, "READY");
                    writer.commit();
                }
                verify(port, false, RequestJoinServerTest::checkTotals);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", totals),
                    port -> verify(port, true, RequestJoinServerTest::checkTotals));

            String deadlines = root.resolve("deadlines").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", deadlines), port -> {
                seedDeadlines(port);
                deadlineProfiles(port, false);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", deadlines),
                    port -> deadlineProfiles(port, true));

            String reviews = root.resolve("reviews").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", reviews), port -> {
                seedReviews(port);
                reviewProfiles(port, false);
            });
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", reviews),
                    port -> reviewProfiles(port, true));

            for (var test : List.of(UNORDERED, RANKED)) {
                String groups = root.resolve(test.ordered() ? "ranked" : "groups").toString();
                ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", groups), port -> {
                    seedGroups(port, test.ordered());
                    groupProfiles(port, false, test);
                });
                ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", groups),
                        port -> groupProfiles(port, true, test));
            }
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v8–v11, суммы, сроки и статусы заявок до и после открытия базы");
    }
}
