package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.List;

import static org.altoradb.jdbc.V7PeerTest.connect;

final class V10ServerTest {
    private static final String QUERY = "select amount,d from app.payments where id=?";
    private static final LocalDateTime DATE = LocalDateTime.of(2000, 2, 29, 23, 59, 59);
    private static final BigDecimal KEY = new BigDecimal("10.00");
    private static final BigDecimal FRACTION = new BigDecimal("10.01");
    private static final BigDecimal HUGE = new BigDecimal(BigInteger.ONE, Integer.MIN_VALUE);
    private static final BigDecimal TINY = new BigDecimal(BigInteger.ONE, Integer.MAX_VALUE);

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v10");
    }

    private static void rejected(String code, V9PeerTest.Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Ожидался отказ сервера");
        } catch (V6Session.ServerError expected) {
            check(code.equals(expected.code()));
        }
    }

    private static void row(ResultSet rs, String expected) throws SQLException {
        var md = rs.getMetaData();
        check(md.getColumnType(1) == Types.NUMERIC && "NUMBER".equals(md.getColumnTypeName(1)));
        check(md.getPrecision(1) == 5 && md.getScale(1) == 2);
        check(md.getColumnClassName(1).equals(BigDecimal.class.getName()));
        check(rs.next());
        var number = expected == null ? null : new BigDecimal(expected);
        check(java.util.Objects.equals(number, rs.getBigDecimal(1)) && rs.wasNull() == (number == null));
        check(java.util.Objects.equals(number, rs.getObject("AMOUNT", BigDecimal.class)));
        check(DATE.equals(rs.getObject(2, LocalDateTime.class)) && !rs.next());
    }

    private static void read(PreparedStatement statement, String expected) throws SQLException {
        try (var rs = statement.executeQuery()) {
            row(rs, expected);
        }
    }

    // JDBC нумерует позиции раздельно. Одно имя для двух целей доступно через V6Session.
    private static void shared(int port) throws SQLException {
        try (var session = new V6Session(port, 5000, 10)) {
            try {
                session.prepare("begin sys.dbms_output.get_line(:s,:n); end;");
                throw new AssertionError("Принят блок");
            } catch (SQLFeatureNotSupportedException expected) {
                check(!session.isClosed());
            }
            var add = session.prepare("insert into app.payments values (:k,:v,:v,:d)");
            var query = session.prepare("select amount,rounded from app.payments where id=:k");
            check(add.parameters().size() == 3);
            for (int sign : new int[]{1, -1}) {
                var key = BigDecimal.valueOf(sign);
                var value = BigDecimal.valueOf(12499L * sign, 4);
                var result = session.execute(add, List.of(key, value, DATE));
                check(((V6Session.Count) result).rows().equals(BigInteger.ONE));
                var cursor = (V6Session.Cursor) session.execute(query, List.of(key));
                var rows = session.fetch(cursor, 1);
                check(rows.size() == 1 && rows.get(0).equals(List.of(
                        BigDecimal.valueOf(125L * sign, 2), BigDecimal.valueOf(12L * sign, 1))));
                session.closeCursor(cursor);
            }
            session.transaction("rollback");
            session.release(query);
            session.release(add);
        }
    }

    static void run(int port) throws SQLException {
        try (var a = connect(port, 10); var b = connect(port, 9); var s = a.createStatement()) {
            s.execute("create table app.payments (id number primary key, amount number(5,2), "
                    + "rounded number(4,1) not null, d date)");
            shared(port);
            V8ServerTest.types(a.getMetaData());
            try (var columns = a.getMetaData().getColumns(null, "APP", "PAYMENTS", "AMOUNT")) {
                check(columns.next() && columns.getInt("DATA_TYPE") == Types.NUMERIC);
                check(columns.getInt("COLUMN_SIZE") == 5 && columns.getInt("DECIMAL_DIGITS") == 2);
                check(!columns.next());
            }
            a.setAutoCommit(false);
            try (var add = a.prepareStatement("insert into app.payments values (?,?,?,?)");
                 var change = a.prepareStatement("update app.payments set amount=? where id=?");
                 var delete = a.prepareStatement("delete from app.payments where id=?");
                 var local = a.prepareStatement(QUERY);
                 var remote = b.prepareStatement(QUERY)) {
                local.setBigDecimal(1, KEY);
                remote.setInt(1, 10);
                add.setBigDecimal(1, new BigDecimal("1E+1"));
                add.setObject(2, new BigDecimal("-1.235"), Types.NUMERIC);
                add.setNull(3, Types.DECIMAL);
                add.setObject(4, DATE);
                rejected("NOT_NULL", add::executeUpdate);
                add.setBigDecimal(3, new BigDecimal("999.95"));
                rejected("NUMERIC_OVERFLOW", add::executeUpdate);
                add.setBigDecimal(3, BigDecimal.ONE);
                check(add.executeUpdate() == 1);
                read(local, "-1.24");
                try (var rows = remote.executeQuery()) {
                    check(!rows.next());
                }
                a.commit();
                read(remote, "-1.24");

                change.setObject(1, new BigDecimal("9.995"), Types.DECIMAL);
                change.setBigDecimal(2, KEY);
                check(change.executeUpdate() == 1 && change.executeUpdate() == 1);
                for (var n : List.of(new BigDecimal("999.995"), HUGE)) {
                    change.setBigDecimal(1, n);
                    rejected("NUMERIC_OVERFLOW", change::executeUpdate);
                }
                change.setObject(1, BigDecimal.ONE);
                try (var snapshot = remote.executeQuery()) {
                    for (var bad : List.of(FRACTION, new BigDecimal("9223372036854775808"), HUGE, TINY)) {
                        change.setObject(2, bad);
                        delete.setBigDecimal(1, bad);
                        local.setBigDecimal(1, bad);
                        rejected("NUMERIC_OVERFLOW", change::executeUpdate);
                        rejected("NUMERIC_OVERFLOW", delete::executeUpdate);
                        rejected("NUMERIC_OVERFLOW", local::executeQuery);
                    }
                    local.setBigDecimal(1, KEY);
                    read(local, "10.00");
                    a.commit();
                    row(snapshot, "-1.24");
                }
                read(remote, "10.00");
                change.setObject(2, KEY, Types.INTEGER);
                for (var n : List.of(TINY, new BigDecimal(BigInteger.ZERO, Integer.MIN_VALUE))) {
                    change.setBigDecimal(1, n);
                    check(change.executeUpdate() == 1);
                    read(local, "0.00");
                }
                change.setObject(1, null, Types.NUMERIC);
                check(change.executeUpdate() == 1);
                read(local, null);
                delete.setObject(1, KEY);
                check(delete.executeUpdate() == 1);
                a.rollback();
                read(local, "10.00");
            }
            s.execute("drop table app.payments");
        }
        System.out.println("OK JDBC v10, точные числа, DATE, снимки и откат");
    }
}
