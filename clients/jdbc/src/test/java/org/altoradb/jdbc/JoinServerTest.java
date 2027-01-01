package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.util.HashMap;
import java.util.Map;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Первый числовой случай duplicates_nulls_and_collisions из core/tests/join_comparison.rs. */
final class JoinServerTest {
    private static final Integer[] A = {0, 1, 1, null, 9};
    private static final Integer[] B = {1, 0, 1, 1, null, null, 7, 8};
    private static final String FORWARD = "select a.id,b.id from a inner join b on b.k=a.k";
    private static final String REVERSE = "select a.id,b.id from b join a on b.k=a.k";

    private record Pair(long left, long right) {}

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушен контракт соединения таблиц JDBC");
    }

    private static void seed(Connection writer, String table, Integer[] keys) throws SQLException {
        try (var ddl = writer.createStatement()) {
            ddl.executeUpdate("create table " + table + "(id number primary key,k number)");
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

    private static Map<Pair, Integer> pairs(Integer[] a, Integer[] b) {
        var expected = new HashMap<Pair, Integer>();
        for (int i = 0; i < a.length; i++) {
            for (int j = 0; j < b.length; j++) {
                if (a[i] != null && a[i].equals(b[j])) {
                    expected.merge(new Pair(i + 1, j + 1), 1, Integer::sum);
                }
            }
        }
        return expected;
    }

    private static void describe(ResultSetMetaData md, boolean typed) throws SQLException {
        check(md != null && md.getColumnCount() == 2);
        for (int i = 1; i <= 2; i++) {
            check("ID".equals(md.getColumnLabel(i)) && "ID".equals(md.getColumnName(i)));
            check(md.getColumnType(i) == Types.NUMERIC && "NUMBER".equals(md.getColumnTypeName(i)));
            check(BigDecimal.class.getName().equals(md.getColumnClassName(i)));
            check(md.getPrecision(i) == 19 && md.getScale(i) == 0);
            check(md.isNullable(i) == (typed ? ResultSetMetaData.columnNoNulls : ResultSetMetaData.columnNullableUnknown));
        }
    }

    @FunctionalInterface
    private interface Change {
        void apply() throws SQLException;
    }

    private static void read(PreparedStatement q, boolean typed, int size,
                             Map<Pair, Integer> expected, Change afterFirstBatch) throws SQLException {
        describe(q.getMetaData(), typed);
        q.setFetchSize(size);
        var actual = new HashMap<Pair, Integer>();
        try (var rs = q.executeQuery()) {
            describe(rs.getMetaData(), typed);
            check(rs.getFetchSize() == size && rs.findColumn("ID") == 1);
            int count = 0;
            while (rs.next()) {
                long left = rs.getLong(1);
                check(!rs.wasNull() && rs.getLong("ID") == left);
                long right = rs.getLong(2);
                check(!rs.wasNull());
                actual.merge(new Pair(left, right), 1, Integer::sum);
                if (++count == size) afterFirstBatch.apply();
            }
            check(!rs.next() && actual.equals(expected));
        }
    }

    private static void scenario(int port, int version, Integer extensions) throws SQLException {
        boolean typed = version >= 8;
        try (var writer = connect(port, version, extensions);
             var reader = connect(port, version, extensions);
             var change = writer.createStatement()) {
            writer.setAutoCommit(false);
            seed(writer, "a", A);
            seed(writer, "b", B);
            try (var forward = reader.prepareStatement(FORWARD);
                 var reverse = reader.prepareStatement(REVERSE)) {
                var initial = pairs(A, B);
                read(reverse, typed, 1, initial, () -> {});
                read(forward, typed, 2, initial, () -> {
                    check(change.executeUpdate("update a set k=1 where k=0") == 1);
                    check(change.executeUpdate("update b set k=1 where k=0") == 1);
                    writer.commit();
                });
                var a = A.clone();
                var b = B.clone();
                a[0] = b[1] = 1;
                var committed = pairs(a, b);
                read(forward, typed, 5, committed, () -> {
                    check(change.executeUpdate("delete from a where k=1") == 3);
                    check(change.executeUpdate("delete from b where k=1") == 4);
                    try (var own = writer.prepareStatement(FORWARD)) {
                        read(own, typed, 3, Map.of(), () -> {});
                    }
                    read(reverse, typed, 3, committed, () -> {});
                    writer.rollback();
                });
                read(forward, typed, 1024, committed, () -> {});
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
