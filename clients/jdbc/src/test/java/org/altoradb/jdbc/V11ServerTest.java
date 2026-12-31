package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;

import static org.altoradb.jdbc.V7PeerTest.connect;
import static org.altoradb.jdbc.V9PeerTest.unsupported;

final class V11ServerTest {
    private static final LocalDateTime MIDNIGHT = LocalDateTime.of(2024, 3, 1, 0, 0);
    private static final LocalDateTime BEFORE = MIDNIGHT.minusSeconds(1);
    private static final LocalDateTime AFTER = MIDNIGHT.plusSeconds(1);
    private static final String SELECT = "select id from app.events where d = ? order by id";
    private static final String UPDATE = "update app.events set d = ? where d = ?";
    private static final String DELETE = "delete from app.events where d = ?";

    private static final String BY_AMOUNT = "select id from app.events where amount = ? order by id";
    private static final String CHANGE_AMOUNT = "update app.events set amount = ? where amount = ?";
    private static final String REMOVE_AMOUNT = "delete from app.events where amount = ?";
    private static final BigDecimal BELOW = new BigDecimal("1.24" + "9".repeat(35));
    private static final BigDecimal EXACT = new BigDecimal("1.2500");
    private static final BigDecimal TEN = new BigDecimal("1E+1");

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v11 на сервере");
    }

    private static void mismatch(V9PeerTest.Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Ожидалась ошибка типа");
        } catch (V6Session.ServerError expected) {
            check("TYPE_MISMATCH".equals(expected.code()));
        }
    }

    private static void legacy(int port) throws SQLException {
        for (int version = 8; version <= 10; version++) {
            try (var old = connect(port, version)) {
                noNumbers(old);
                noDates(old);
            }
        }
    }

    private static void noNumbers(Connection c) throws SQLException {
        mismatch(() -> c.prepareStatement(BY_AMOUNT));
        mismatch(() -> c.prepareStatement(CHANGE_AMOUNT));
        mismatch(() -> c.prepareStatement(REMOVE_AMOUNT));
    }

    private static void noDates(Connection c) throws SQLException {
        mismatch(() -> c.prepareStatement(SELECT));
        mismatch(() -> c.prepareStatement(UPDATE));
        mismatch(() -> c.prepareStatement(DELETE));
        try (var query = c.prepareStatement("select d from app.events where id=?");
             var delete = c.prepareStatement("delete from app.events where id=?")) {
            unsupported(() -> query.setObject(1, MIDNIGHT));
            unsupported(() -> delete.setNull(1, Types.TIMESTAMP));
        }
    }

    private static void ids(PreparedStatement query, int... expected) throws SQLException {
        try (var rows = query.executeQuery()) {
            for (int id : expected) check(rows.next() && rows.getInt(1) == id);
            check(!rows.next());
        }
    }

    private static void compare(Connection c, String op, int... expected) throws SQLException {
        try (var query = c.prepareStatement("select id from app.events where d " + op + " ? order by id")) {
            query.setFetchSize(1);
            query.setObject(1, MIDNIGHT, Types.TIMESTAMP);
            ids(query, expected);
            query.setNull(1, Types.TIMESTAMP);
            ids(query);
            query.setString(1, MIDNIGHT.toString());
            mismatch(query::executeQuery);
            query.setObject(1, MIDNIGHT);
            ids(query, expected);
        }
    }

    private static void changes(Connection c) throws SQLException {
        try (var query = c.prepareStatement(SELECT);
             var update = c.prepareStatement(UPDATE);
             var delete = c.prepareStatement(DELETE);
             var change = c.prepareStatement("update app.events set amount = ? where d = ?");
             var read = c.prepareStatement("select d, amount from app.events where d = ?")) {
            query.setObject(1, MIDNIGHT);
            update.setObject(1, BEFORE);
            update.setObject(2, null, Types.TIMESTAMP);
            delete.setNull(1, Types.TIMESTAMP);
            check(update.executeUpdate() == 0 && delete.executeUpdate() == 0);
            update.setBigDecimal(2, BigDecimal.ONE);
            delete.setLong(1, 1);
            mismatch(update::executeUpdate);
            mismatch(delete::executeUpdate);
            ids(query, 2, 3);

            update.setObject(2, MIDNIGHT);
            check(update.executeUpdate() == 2);
            ids(query);
            query.setObject(1, BEFORE);
            ids(query, 1, 2, 3);
            change.setBigDecimal(1, new BigDecimal("-1.235"));
            change.setObject(2, BEFORE);
            check(change.executeUpdate() == 3);
            read.setObject(1, BEFORE);
            try (var rows = read.executeQuery()) {
                for (int i = 0; i < 3; i++) {
                    check(rows.next() && BEFORE.equals(rows.getObject(1, LocalDateTime.class)));
                    check(new BigDecimal("-1.24").equals(rows.getBigDecimal(2)));
                }
                check(!rows.next());
            }
            delete.setObject(1, BEFORE);
            check(delete.executeUpdate() == 3 && delete.executeUpdate() == 0);
            ids(query);
            c.rollback();
            ids(query, 1);
            query.setObject(1, MIDNIGHT);
            ids(query, 2, 3);
        }
    }

    private static void threshold(Connection c, String op, int... expected) throws SQLException {
        try (var query = c.prepareStatement("select id from app.events where amount " + op + " ? order by id")) {
            query.setFetchSize(1);
            query.setBigDecimal(1, BELOW);
            ids(query, expected);
            query.setNull(1, Types.NUMERIC);
            ids(query);
        }
    }

    private static void numbers(Connection c) throws SQLException {
        c.setAutoCommit(false);
        threshold(c, "=");
        threshold(c, "<>", 1, 2, 3, 4);
        threshold(c, "<", 1);
        threshold(c, "<=", 1);
        threshold(c, ">", 2, 3, 4);
        threshold(c, ">=", 2, 3, 4);
        try (var query = c.prepareStatement(BY_AMOUNT);
             var update = c.prepareStatement(CHANGE_AMOUNT);
             var delete = c.prepareStatement(REMOVE_AMOUNT);
             var assign = c.prepareStatement("update app.events set d = ? where amount = ?")) {
            query.setObject(1, EXACT, Types.NUMERIC);
            ids(query, 2, 3);
            query.setBigDecimal(1, TEN.negate());
            ids(query, 1);
            query.setLong(1, 10);
            ids(query, 4);
            query.setBigDecimal(1, new BigDecimal(BigInteger.ONE, Integer.MIN_VALUE));
            ids(query);
            query.setBigDecimal(1, new BigDecimal(BigInteger.ONE, Integer.MAX_VALUE));
            ids(query);

            update.setBigDecimal(1, new BigDecimal("-1.235"));
            update.setNull(2, Types.DECIMAL);
            delete.setObject(1, null, Types.NUMERIC);
            check(update.executeUpdate() == 0 && delete.executeUpdate() == 0);
            update.setBigDecimal(2, BELOW);
            delete.setBigDecimal(1, BELOW);
            check(update.executeUpdate() == 0 && delete.executeUpdate() == 0);
            query.setString(1, "x");
            update.setString(2, "x");
            delete.setString(1, "x");
            mismatch(query::executeQuery);
            mismatch(update::executeUpdate);
            mismatch(delete::executeUpdate);
            query.setBigDecimal(1, EXACT);
            ids(query, 2, 3);

            assign.setObject(1, BEFORE);
            assign.setBigDecimal(2, EXACT);
            check(assign.executeUpdate() == 2);
            update.setObject(2, TEN.negate(), Types.DECIMAL);
            check(update.executeUpdate() == 1);
            query.setBigDecimal(1, new BigDecimal("-1.24"));
            ids(query, 1);
            delete.setBigDecimal(1, TEN);
            check(delete.executeUpdate() == 1 && delete.executeUpdate() == 0);
            query.setBigDecimal(1, TEN);
            ids(query);
            c.rollback();
            ids(query, 4);
            query.setBigDecimal(1, TEN.negate());
            ids(query, 1);
        }
    }

    private static void modes(int port) throws SQLException {
        try (var none = connect(port, 11, 0); var dates = connect(port, 11, 512);
             var decimal = connect(port, 11, 1024); var both = connect(port, 11, 1536)) {
            noDates(none);
            noNumbers(none);
            noDates(decimal);
            noNumbers(dates);
            numbers(decimal);
            compare(dates, "=", 2, 3);
            numbers(both);
            compare(both, "=", 2, 3);
            noNumbers(none);
            noDates(decimal);
        }
    }

    static void run(int port) throws SQLException {
        try (var c = connect(port, 11); var s = c.createStatement()) {
            s.execute("create table app.events(id number primary key, d date, amount number(5,2))");
            c.setAutoCommit(false);
            legacy(port);
            noNumbers(c);
            try (var add = c.prepareStatement("insert into app.events values (?,?,?)")) {
                BigDecimal[] amounts = {TEN.negate(), EXACT, EXACT, TEN, null};
                int id = 0;
                for (var value : new LocalDateTime[]{BEFORE, MIDNIGHT, MIDNIGHT, AFTER, null}) {
                    add.setBigDecimal(3, amounts[id]);
                    add.setInt(1, ++id);
                    add.setObject(2, value, Types.TIMESTAMP);
                    check(add.executeUpdate() == 1);
                }
            }
            c.commit();
            modes(port);
            compare(c, "=", 2, 3);
            compare(c, "<>", 1, 4);
            compare(c, "<", 1);
            compare(c, "<=", 1, 2, 3);
            compare(c, ">", 4);
            compare(c, ">=", 2, 3, 4);
            changes(c);
            s.execute("drop table app.events");
        }
        System.out.println("OK JDBC v11, сравнения DATE и NUMBER, изменения, повтор и откат");
    }
}
