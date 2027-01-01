package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.util.ArrayList;
import java.util.List;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Первый числовой случай duplicates_nulls_and_collisions из core/tests/join_comparison.rs. */
final class JoinServerTest {
    private static final Integer[] A = {0, 1, 1, null, 9};
    private static final Integer[] B = {1, 0, 1, 1, null, null, 7, 8};
    private static final String FORWARD = "select a.id,b.id from a inner join b on b.k=a.k";
    private static final String REVERSE = "select a.id,b.id from b join a on b.k=a.k";

    private static final String LEFT = "select a.id,b.id from a left join b on b.k=a.k";
    private static final String OUTER = "select a.id,b.id from a left outer join b on a.k=b.k";

    private record Pair(long left, Long right) {}

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушен контракт соединения таблиц JDBC");
    }

    private static void seed(Connection writer, String table, String key, Integer[] keys) throws SQLException {
        try (var ddl = writer.createStatement()) {
            ddl.executeUpdate("create table " + table + "(id number primary key," + key + " number)");
        }
        try (var add = writer.prepareStatement("insert into " + table + " values(?,?)")) {
            for (int i = 0; i < keys.length; i++) {
                add.setInt(1, i + 1);
                if (keys[i] == null) add.setNull(2, Types.NUMERIC);
                else add.setInt(2, keys[i]);
                check(add.executeUpdate() == 1);
            }
        }
        writer.commit();
    }

    private static List<Pair> pairs(Integer[] a, Integer[] b, boolean outer) {
        var expected = new ArrayList<Pair>();
        // Пустые правые ключи предшествуют остальным при убывании.
        if (outer) {
            for (int i = 0; i < a.length; i++) {
                if (a[i] == null || !java.util.Arrays.asList(b).contains(a[i])) expected.add(new Pair(i + 1, null));
            }
        }
        for (int j = b.length - 1; j >= 0; j--) {
            for (int i = 0; i < a.length; i++) {
                if (a[i] != null && a[i].equals(b[j])) expected.add(new Pair(i + 1, j + 1L));
            }
        }
        return expected;
    }

    private static void describe(ResultSetMetaData md, boolean typed, boolean outer, List<String> names)
            throws SQLException {
        check(md != null && md.getColumnCount() == 2);
        for (int i = 1; i <= 2; i++) {
            String name = names.get(i - 1);
            check(name.equals(md.getColumnLabel(i)) && name.equals(md.getColumnName(i)));
            check(md.getColumnType(i) == Types.NUMERIC && "NUMBER".equals(md.getColumnTypeName(i)));
            check(BigDecimal.class.getName().equals(md.getColumnClassName(i)));
            check(md.getPrecision(i) == 19 && md.getScale(i) == 0);
            int nullable = ResultSetMetaData.columnNullableUnknown;
            if (typed) nullable = outer && i == 2 ? ResultSetMetaData.columnNullable : ResultSetMetaData.columnNoNulls;
            check(md.isNullable(i) == nullable);
        }
    }

    @FunctionalInterface
    interface Change {
        void apply() throws SQLException;
    }

    private static void read(PreparedStatement q, boolean typed, boolean outer, int size,
                             List<Pair> expected, boolean ordered, Change afterFirstBatch) throws SQLException {
        describe(q.getMetaData(), typed, outer, List.of("ID", "ID"));
        q.setFetchSize(size);
        var actual = new ArrayList<Pair>();
        try (var rs = q.executeQuery()) {
            describe(rs.getMetaData(), typed, outer, List.of("ID", "ID"));
            check(rs.getFetchSize() == size && rs.findColumn("ID") == 1);
            int count = 0;
            while (rs.next()) {
                long left = rs.getLong(1);
                check(!rs.wasNull() && rs.getLong("ID") == left);
                long right = rs.getLong(2);
                boolean missing = rs.wasNull();
                if (missing) check(outer && right == 0 && rs.getObject(2) == null && rs.wasNull());
                actual.add(new Pair(left, missing ? null : right));
                if (++count == size) afterFirstBatch.apply();
            }
            check(!rs.next() && actual.size() == expected.size());
            // В запросах без сортировки сверяем уникальные пары первичных ключей.
            check(ordered ? actual.equals(expected) : actual.containsAll(expected));
        }
    }

    static void rejectPrepare(Connection reader, String sql, String code) throws SQLException {
        PreparedStatement statement;
        try {
            statement = reader.prepareStatement(sql);
        } catch (V6Session.ServerError e) {
            check(code.equals(e.code()));
            return;
        }
        statement.close();
        throw new AssertionError("Профиль принял неподдерживаемый запрос");
    }

    private static void rejectLegacy(Connection reader, int version, boolean outer) throws SQLException {
        String join = outer ? "left join" : "inner join";
        for (String fields : List.of("count(*)", "sum(a.k)", "count(*),sum(a.k)")) {
            String sql = "select " + fields + " from a " + join + " b on a.k=b.k";
            rejectPrepare(reader, sql, "SYNTAX");
        }
        // В v7 TO_DATE вне DUAL отклоняется до разбора JOIN.
        String groups = "select b.k,count(*) from a " + join + " b on b.k=a.k";
        rejectPrepare(reader, groups + " group by b.k", "SYNTAX");
        String cutoff = "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')";
        String literalError = version == 7 ? "TYPE_MISMATCH" : "SYNTAX";
        String query = (outer ? LEFT : FORWARD) + " where a.k <= ";
        rejectPrepare(reader, query + cutoff, literalError);
        rejectPrepare(reader, query + "?", "SYNTAX");
        rejectPrepare(reader, groups + " where a.k <= " + cutoff + " group by b.k", literalError);
        rejectPrepare(reader, groups + " where a.k <= ? group by b.k", "SYNTAX");
        String ranking = " having count(*) >= 2 order by count(*) desc, b.k";
        rejectPrepare(reader, groups + " where a.k <= " + cutoff + " group by b.k" + ranking, literalError);
        rejectPrepare(reader, groups + " where a.k <= ? group by b.k" + ranking, "SYNTAX");
    }

    static void readIds(PreparedStatement query, List<Integer> expected, Change afterFirst) throws SQLException {
        var md = query.getMetaData();
        check(md.getColumnCount() == 1 && "ID".equals(md.getColumnLabel(1)));
        check(md.getColumnType(1) == Types.NUMERIC);
        query.setFetchSize(1);
        try (var rows = query.executeQuery()) {
            check(rows.getFetchSize() == 1 && rows.getMetaData().getColumnCount() == 1);
            for (int i = 0; i < expected.size(); i++) {
                check(rows.next() && rows.getLong("ID") == expected.get(i) && !rows.wasNull());
                if (i == 0) afterFirst.apply();
            }
            check(!rows.next());
        }
    }

    private static void staffExists(Connection reader, int version) throws SQLException {
        for (boolean negated : new boolean[]{false, true}) {
            String sql = "select m.id from app.staff m where " + (negated ? "not " : "")
                    + "exists (select 1 from app.staff e where m.id=e.manager_id%s) order by m.id";
            try (var query = reader.prepareStatement(sql.formatted(""))) {
                readIds(query, negated ? List.of(2, 3, 4) : List.of(1), () -> {});
            }
            if (version < 8) {
                String date = " and e.id <= to_date('2028-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS')";
                rejectPrepare(reader, sql.formatted(date), version == 7 ? "TYPE_MISMATCH" : "SYNTAX");
                rejectPrepare(reader, sql.formatted(" and e.id <= ?"), "SYNTAX");
            }
        }
    }

    private static void staffPairs(Connection reader, int version) throws SQLException {
        boolean typed = version >= 8;
        var names = List.of("EMPLOYEE_ID", "MANAGER_ID");
        var all = List.of(new Pair(1, null), new Pair(2, 1L), new Pair(3, 1L), new Pair(4, null));
        String fields = "select e.id as employee_id, m.id as manager_id";
        String left = " from app.staff e left join app.staff m on e.manager_id=m.id";
        String inner = " from app.staff e inner join app.staff m on e.manager_id=m.id";
        record Case(String from, boolean outer, List<Pair> expected) {}
        for (var test : List.of(new Case(left, true, all), new Case(inner, false, all.subList(1, 3)),
                new Case(left + " where m.id is null", true, List.of(all.get(0), all.get(3))))) {
            try (var q = reader.prepareStatement(fields + test.from + " order by e.id")) {
                describe(q.getMetaData(), typed, test.outer, names);
                q.setFetchSize(1);
                try (var rs = q.executeQuery()) {
                    describe(rs.getMetaData(), typed, test.outer, names);
                    check(rs.getFetchSize() == 1);
                    check(rs.findColumn("EMPLOYEE_ID") == 1 && rs.findColumn("MANAGER_ID") == 2);
                    for (var pair : test.expected) {
                        check(rs.next() && rs.getLong("EMPLOYEE_ID") == pair.left && !rs.wasNull());
                        long manager = rs.getLong("MANAGER_ID");
                        check(rs.wasNull() == (pair.right == null));
                        if (pair.right == null) check(manager == 0 && rs.getObject("MANAGER_ID") == null && rs.wasNull());
                        else check(manager == pair.right);
                    }
                    check(!rs.next());
                }
            }
        }
        try (var q = reader.prepareStatement("select e.id,m.id" + left + " order by e.id")) {
            read(q, typed, true, 1, all, true, () -> {});
        }
        if (!typed) {
            rejectPrepare(reader, "select count(*),sum(e.manager_id)" + left, "SYNTAX");
            String filter = fields + left + " where e.manager_id <= ";
            rejectPrepare(reader, filter + "to_date('2024-03-01 00:00:00','YYYY-MM-DD HH24:MI:SS')",
                    version == 7 ? "TYPE_MISMATCH" : "SYNTAX");
            rejectPrepare(reader, filter + "?", "SYNTAX");
        }
    }

    private static void scenario(int port, int version, Integer extensions) throws SQLException {
        try (var c = connect(port, version, extensions); var ddl = c.createStatement()) {
            c.setAutoCommit(false);
            seed(c, "app.staff", "manager_id", new Integer[]{null, 1, 1, 9});
            staffPairs(c, version);
            staffExists(c, version);
            ddl.executeUpdate("drop table app.staff");
        }
        for (boolean ordered : new boolean[]{false, true}) {
            scenario(port, version, extensions, false, ordered);
            scenario(port, version, extensions, true, ordered);
        }
    }

    private static void scenario(int port, int version, Integer extensions, boolean outer,
                                 boolean ordered) throws SQLException {
        boolean typed = version >= 8;
        String suffix = ordered ? " order by b.id desc, a.id" : "";
        String sql = (outer ? LEFT : FORWARD) + suffix;
        // Для LEFT одна строка теряет все совпадения, другая получает их.
        int changed = outer ? 4 : 0;
        try (var writer = connect(port, version, extensions);
             var reader = connect(port, version, extensions);
             var change = writer.createStatement()) {
            writer.setAutoCommit(false);
            seed(writer, "a", "k", A);
            seed(writer, "b", "k", B);
            if (!typed && !ordered) rejectLegacy(reader, version, outer);
            try (var forward = reader.prepareStatement(sql);
                 var reverse = reader.prepareStatement(outer ? OUTER : REVERSE)) {
                var initial = pairs(A, B, outer);
                // Проверяем также метаданные пустых результатов и фильтр вне проекции.
                record Filter(String predicate, List<Pair> expected) {}
                for (var filter : List.of(
                        new Filter("b.id is null", initial.stream().filter(p -> p.right == null).toList()),
                        new Filter("b.k is not null", pairs(A, B, false)),
                        new Filter("a.k is null", outer ? List.of(new Pair(4, null)) : List.of()),
                        new Filter("a.k is not null", initial.stream().filter(p -> p.left != 4).toList()))) {
                    String filtered = (outer ? LEFT : FORWARD) + " where " + filter.predicate() + suffix;
                    try (var q = reader.prepareStatement(filtered)) {
                        read(q, typed, outer, 1, filter.expected(), ordered, () -> {});
                    }
                }
                read(reverse, typed, outer, 1, initial, false, () -> {});
                read(forward, typed, outer, 2, initial, ordered, () -> {
                    check(change.executeUpdate("update a set k=1 where k=" + A[changed]) == 1);
                    check(change.executeUpdate("update b set k=1 where k=0") == 1);
                    writer.commit();
                });
                var a = A.clone();
                var b = B.clone();
                a[changed] = b[1] = 1;
                var committed = pairs(a, b, outer);
                read(forward, typed, outer, 5, committed, ordered, () -> {
                    check(change.executeUpdate("delete from a where k=1") == 3);
                    check(change.executeUpdate("delete from b where k=1") == 4);
                    try (var own = writer.prepareStatement(sql)) {
                        List<Pair> remaining = outer
                                ? List.of(new Pair(1, null), new Pair(4, null)) : List.of();
                        read(own, typed, outer, 3, remaining, ordered, () -> {});
                    }
                    read(reverse, typed, outer, 3, committed, false, () -> {});
                    writer.rollback();
                });
                read(forward, typed, outer, 1024, committed, ordered, () -> {});
            }
            change.executeUpdate("drop table b");
            change.executeUpdate("drop table a");
        }
    }

    static void run(int port, boolean typed) throws SQLException {
        if (typed) {
            for (int version = 8; version <= 10; version++) scenario(port, version, null);
            for (int mask : new int[]{0, 512, 1024, 1536}) scenario(port, 11, mask);
        } else {
            for (int version = 6; version <= 7; version++) scenario(port, version, null);
        }
        System.out.println("OK JDBC " + (typed ? "v8–v11" : "v6–v7") + ", пары, метаданные, порции и снимки");
    }
}
