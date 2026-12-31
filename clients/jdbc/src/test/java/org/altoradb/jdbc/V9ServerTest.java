package org.altoradb.jdbc;

import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;

import static org.altoradb.jdbc.V7PeerTest.connect;
import static org.altoradb.jdbc.V9PeerTest.unsupported;

/** Пишем через JDBC v9, читаем из обеих сессий на одной типизированной базе. */
final class V9ServerTest {
    private static final LocalDateTime FIRST = LocalDateTime.of(1, 1, 1, 0, 0);
    private static final LocalDateTime LAST = LocalDateTime.of(9999, 12, 31, 23, 59, 59);
    private static final LocalDateTime LEAP = LocalDateTime.of(2024, 2, 29, 12, 34, 56);
    private static final String QUERY = "select d from app.events where id = ?";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v9 на сервере");
    }

    private static void row(ResultSet rows, LocalDateTime expected) throws SQLException {
        var md = rows.getMetaData();
        check(md.getColumnType(1) == Types.TIMESTAMP && "DATE".equals(md.getColumnTypeName(1)));
        check(md.getColumnClassName(1).equals(LocalDateTime.class.getName()));
        check(md.getPrecision(1) == 19 && md.getScale(1) == 0);
        check(rows.next());
        check(java.util.Objects.equals(expected, rows.getObject(1)) && rows.wasNull() == (expected == null));
        check(java.util.Objects.equals(expected, rows.getObject("D", LocalDateTime.class))
                && rows.wasNull() == (expected == null));
        check(!rows.next());
    }

    private static void read(PreparedStatement query, LocalDateTime expected) throws SQLException {
        try (var rows = query.executeQuery()) {
            row(rows, expected);
        }
    }

    static void run(int port) throws SQLException {
        try (var a = connect(port, 9); var b = connect(port, 8); var s = a.createStatement()) {
            s.execute("create table app.events(id number primary key, d date)");
            V8ServerTest.types(a.getMetaData());
            try (var columns = a.getMetaData().getColumns(null, "APP", "EVENTS", "D")) {
                check(columns.next() && columns.getInt("DATA_TYPE") == Types.TIMESTAMP);
                check("DATE".equals(columns.getString("TYPE_NAME")) && columns.getInt("COLUMN_SIZE") == 19);
                check(columns.getInt("DECIMAL_DIGITS") == 0 && !columns.wasNull() && !columns.next());
            }
            a.setAutoCommit(false);
            try (var add = a.prepareStatement("insert into app.events values (?, ?)");
                 var change = a.prepareStatement("update app.events set d = ? where id = ?");
                 var delete = a.prepareStatement("delete from app.events where id = ?");
                 var local = a.prepareStatement(QUERY);
                 var remote = b.prepareStatement(QUERY)) {
                unsupported(() -> local.setObject(1, LEAP));
                unsupported(() -> delete.setObject(1, LEAP, Types.TIMESTAMP));
                local.setInt(1, 1);
                remote.setInt(1, 1);
                add.setInt(1, 1);
                add.setObject(2, FIRST);
                check(add.executeUpdate() == 1);
                read(local, FIRST);
                add.setInt(1, 2);
                add.setNull(2, Types.TIMESTAMP);
                check(add.executeUpdate() == 1);
                try (var rows = remote.executeQuery()) {
                    check(!rows.next());
                }
                a.commit();
                remote.setInt(1, 2);
                read(remote, null);
                remote.setInt(1, 1);
                read(remote, FIRST);

                change.setObject(1, LEAP, Types.TIMESTAMP);
                change.setObject(2, LEAP);
                try {
                    change.executeUpdate();
                    throw new AssertionError("Принята дата в предикате");
                } catch (V6Session.ServerError e) {
                    check("TYPE_MISMATCH".equals(e.code()));
                }
                read(local, FIRST);
                change.setInt(2, 1);
                check(change.executeUpdate() == 1);
                read(local, LEAP);
                try (var snapshot = remote.executeQuery()) {
                    a.commit();
                    row(snapshot, FIRST);
                }
                read(remote, LEAP);
                // В Europe/Berlin это время пропущено при переводе часов.
                var gap = LocalDateTime.of(2024, 3, 31, 2, 30, 1);
                change.setObject(1, gap);
                check(change.executeUpdate() == 1);
                read(local, gap);
                change.setObject(1, LAST);
                unsupported(() -> change.setObject(1, LAST, Types.VARCHAR));
                check(change.executeUpdate() == 1);
                check(change.executeUpdate() == 1);
                read(local, LAST);
                a.rollback();
                read(local, LEAP);

                change.clearParameters();
                change.setInt(2, 1);
                try {
                    change.executeUpdate();
                    throw new AssertionError("Сохранилась привязка после clearParameters");
                } catch (SQLException e) {
                    check("07001".equals(e.getSQLState()));
                }
                change.setObject(1, null, Types.TIMESTAMP);
                check(change.executeUpdate() == 1);
                a.commit();
                read(remote, null);
            }
            s.execute("drop table app.events");
        }
        System.out.println("OK JDBC v9, запись DATE и NULL, видимость и повторное выполнение");
    }
}
