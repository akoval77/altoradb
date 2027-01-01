package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.PreparedStatement;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Сводка обычной таблицы через открытый JDBC на реальном altorad. */
final class SummaryServerTest {
    private static final int DATE = 512;
    private static final int DECIMAL = 1024;
    private static final LocalDateTime DAY = LocalDateTime.of(2024, 3, 1, 0, 0);
    private static final String LEDGER = " from app.summary_ledger";
    private static final String BY_DATE = " where due <= ?";
    private static final String BY_AMOUNT = " where amount <= ?";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушен контракт сводки JDBC");
    }

    private enum Form {
        COUNT("count(*)", "COUNT", null),
        SUM("sum(amount)", null, "SUM"),
        BOTH("count(*),sum(amount)", "COUNT", "SUM"),
        ALIASES("count(*) as entries,sum(amount) as total", "ENTRIES", "TOTAL");

        private final String expression;
        private final String count;
        private final String sum;

        Form(String expression, String count, String sum) {
            this.expression = expression;
            this.count = count;
            this.sum = sum;
        }

        PreparedStatement query(Connection c, String suffix) throws SQLException {
            return c.prepareStatement("select " + expression + suffix);
        }

        private static void column(ResultSetMetaData md, int i, String name, int precision,
                                   int scale, int nullable) throws SQLException {
            check(name.equals(md.getColumnName(i)) && name.equals(md.getColumnLabel(i)));
            check(md.getColumnType(i) == Types.NUMERIC && "NUMBER".equals(md.getColumnTypeName(i)));
            check(BigDecimal.class.getName().equals(md.getColumnClassName(i)));
            check(md.getPrecision(i) == precision && md.getScale(i) == scale && md.isNullable(i) == nullable);
        }

        private void describe(ResultSetMetaData md, int scale) throws SQLException {
            check(md != null && md.getColumnCount() == (count != null && sum != null ? 2 : 1));
            if (count != null) column(md, 1, count, 19, 0, ResultSetMetaData.columnNoNulls);
            if (sum != null) column(md, count == null ? 1 : 2, sum, 38, scale, ResultSetMetaData.columnNullable);
        }

        void expect(PreparedStatement q, long size, String total) throws SQLException {
            expect(q, size, total == null ? null : new BigDecimal(total), 2);
        }

        void expect(PreparedStatement q, long size, BigDecimal total, int scale) throws SQLException {
            describe(q.getMetaData(), scale);
            q.setFetchSize(1);
            try (var rs = q.executeQuery()) {
                describe(rs.getMetaData(), scale);
                check(rs.next());
                if (count != null) check(rs.getLong(1) == size && !rs.wasNull());
                if (sum != null) {
                    check(Objects.equals(total, rs.getBigDecimal(sum)) && rs.wasNull() == (total == null));
                    check(Objects.equals(total, rs.getBigDecimal(count == null ? 1 : 2)));
                    check(rs.wasNull() == (total == null));
                }
                if (count != null) check(rs.getLong(count) == size && !rs.wasNull());
                check(!rs.next() && !rs.next());
            }
        }
    }

    private static void refused(Connection c, Form form, String suffix, String code) throws SQLException {
        refused(c, "select " + form.expression + suffix, code);
    }

    private static void refused(Connection c, String sql, String code) throws SQLException {
        try (var q = c.prepareStatement(sql)) {
            q.getMetaData();
            throw new AssertionError("Сервер принял недоступную форму запроса");
        } catch (V6Session.ServerError e) {
            check(code.equals(e.code()));
        }
    }

    private static void failedExecution(PreparedStatement q, String code) throws SQLException {
        try {
            q.executeQuery().close();
            throw new AssertionError("Получен курсор вместо ошибки выполнения");
        } catch (V6Session.ServerError e) {
            check(code.equals(e.code()));
            check(q.getResultSet() == null && q.getUpdateCount() == -1);
        }
    }

    private static void date(Connection c, Form form) throws SQLException {
        try (var q = form.query(c, LEDGER + BY_DATE)) {
            q.setObject(1, DAY.minusSeconds(1), Types.TIMESTAMP);
            form.expect(q, 1, "-1.25");
            q.setObject(1, DAY);
            form.expect(q, 3, "0.00");
            q.setNull(1, Types.TIMESTAMP);
            form.expect(q, 0, null);
            q.setString(1, "bad");
            failedExecution(q, "TYPE_MISMATCH");
            q.setObject(1, DAY.plusSeconds(1));
            form.expect(q, 4, "10.00");
        }
    }

    private static void decimal(Connection c, Form form) throws SQLException {
        try (var q = form.query(c, LEDGER + BY_AMOUNT)) {
            // Округление порога до масштаба столбца ошибочно включило бы ещё одну строку.
            q.setBigDecimal(1, new BigDecimal("1.24" + "9".repeat(35)));
            form.expect(q, 1, "-1.25");
            q.setObject(1, new BigDecimal("1.2500"), Types.NUMERIC);
            form.expect(q, 2, "0.00");
            q.setNull(1, Types.NUMERIC);
            form.expect(q, 0, null);
            q.setString(1, "bad");
            failedExecution(q, "TYPE_MISMATCH");
            q.setBigDecimal(1, new BigDecimal("2.25"));
            form.expect(q, 3, "2.25");
        }
    }

    private static void listColumns(ResultSetMetaData md) throws SQLException {
        check(md.getColumnCount() == 3);
        Form.column(md, 1, "ID", 19, 0, ResultSetMetaData.columnNoNulls);
        Form.column(md, 2, "AMOUNT", 9, 2, ResultSetMetaData.columnNullable);
        check("DUE".equals(md.getColumnLabel(3)) && "DUE".equals(md.getColumnName(3)));
        check(md.getColumnType(3) == Types.TIMESTAMP && "DATE".equals(md.getColumnTypeName(3)));
        check(LocalDateTime.class.getName().equals(md.getColumnClassName(3)));
        check(md.getPrecision(3) == 19 && md.getScale(3) == 0 && md.isNullable(3) == ResultSetMetaData.columnNullable);
    }

    private static void compare(PreparedStatement list, PreparedStatement summary, int date,
                                LocalDateTime due, BigDecimal minimum, int... ids) throws SQLException {
        for (var q : new PreparedStatement[]{list, summary}) {
            q.setObject(date, due, Types.TIMESTAMP);
            q.setBigDecimal(3 - date, minimum);
        }
        listColumns(list.getMetaData());
        BigDecimal sum = null;
        try (var rs = list.executeQuery()) {
            listColumns(rs.getMetaData());
            for (int id : ids) {
                check(rs.next() && rs.getInt(1) == id);
                var amount = rs.getBigDecimal("AMOUNT");
                check(amount != null && amount.compareTo(minimum) >= 0);
                check(!rs.getObject("DUE", LocalDateTime.class).isAfter(due));
                sum = sum == null ? amount : sum.add(amount);
            }
            check(!rs.next());
        }
        Form.BOTH.expect(summary, ids.length, sum, 2);
    }

    private static void combined(Connection c, int extensions, int date) throws SQLException {
        String suffix = LEDGER + (date == 1 ? BY_DATE + " and amount >= ?" : " where amount >= ? and due <= ?");
        String sql = "select id,amount,due" + suffix + " order by id";
        if (extensions != (DATE | DECIMAL)) {
            refused(c, sql, "TYPE_MISMATCH");
            refused(c, Form.BOTH, suffix, "TYPE_MISMATCH");
            return;
        }
        try (var list = c.prepareStatement(sql); var summary = Form.BOTH.query(c, suffix)) {
            list.setFetchSize(1);
            var exact = new BigDecimal("1.25");
            compare(list, summary, date, DAY, exact, 2);
            compare(list, summary, date, DAY, new BigDecimal("1.251"));
            compare(list, summary, date, DAY.minusSeconds(1), exact);
            compare(list, summary, date, null, exact);
            compare(list, summary, date, DAY, null);
            for (var q : new PreparedStatement[]{list, summary}) {
                q.setObject(3 - date, DAY);
                failedExecution(q, "TYPE_MISMATCH");
                q.setBigDecimal(3 - date, exact);
                q.setBigDecimal(date, exact);
                failedExecution(q, "TYPE_MISMATCH");
            }
            compare(list, summary, date, DAY.plusSeconds(1), exact, 2, 4);
        }
    }

    private static void profile(Connection c, int extensions) throws SQLException {
        for (Form f : Form.values()) {
            try (var all = f.query(c, LEDGER)) {
                f.expect(all, 5, "12.25");
            }
            if ((extensions & DATE) != 0) date(c, f);
            else refused(c, f, LEDGER + BY_DATE, "TYPE_MISMATCH");
            if ((extensions & DECIMAL) != 0) decimal(c, f);
            else refused(c, f, LEDGER + BY_AMOUNT, "TYPE_MISMATCH");
            try (var byId = f.query(c, LEDGER + " where id = ?")) {
                byId.setInt(1, 3);
                f.expect(byId, 1, null);
                byId.setInt(1, 0);
                f.expect(byId, 0, null);
                byId.setInt(1, 2);
                f.expect(byId, 1, "1.25");
            }
        }
    }

    private static void insert(PreparedStatement add, int id, String amount, LocalDateTime due) throws SQLException {
        add.setInt(1, id);
        if (amount == null) add.setNull(2, Types.NUMERIC);
        else add.setBigDecimal(2, new BigDecimal(amount));
        add.setObject(3, due, Types.TIMESTAMP);
        check(add.executeUpdate() == 1);
    }

    static void seed(PreparedStatement add) throws SQLException {
        insert(add, 1, "-1.25", DAY.minusSeconds(1));
        insert(add, 2, "1.25", DAY);
        insert(add, 3, null, DAY);
        insert(add, 4, "10.00", DAY.plusSeconds(1));
        insert(add, 5, "2.25", null);
    }

    private static void visibility(Connection c, Connection reader) throws SQLException {
        try (var add = c.prepareStatement("insert into app.summary_ledger values (?,?,?)");
             var own = Form.BOTH.query(c, LEDGER);
             var other = Form.BOTH.query(reader, LEDGER)) {
            Form.BOTH.expect(own, 0, null);
            seed(add);
            Form.BOTH.expect(own, 5, "12.25");
            Form.BOTH.expect(other, 0, null);
            c.commit();
            Form.BOTH.expect(other, 5, "12.25");
            insert(add, 6, "-12.25", DAY);
            Form.BOTH.expect(own, 6, "0.00");
            Form.BOTH.expect(other, 5, "12.25");
            c.rollback();
            Form.BOTH.expect(own, 5, "12.25");
            Form.BOTH.expect(other, 5, "12.25");
        }
    }

    private static void wide(Connection c) throws SQLException {
        try (var ddl = c.createStatement()) {
            ddl.executeUpdate("create table app.summary_wide(id number primary key,amount number(38,3) not null)");
        }
        String source = " from app.summary_wide";
        try (var add = c.prepareStatement("insert into app.summary_wide values (?,?)");
             var pair = Form.BOTH.query(c, source); var sum = Form.SUM.query(c, source);
             var count = Form.COUNT.query(c, source)) {
            for (int sign : new int[]{1, -1}) {
                BigDecimal max = new BigDecimal("9".repeat(38)).movePointLeft(3).multiply(BigDecimal.valueOf(sign));
                Form.BOTH.expect(pair, 0, null, 3);
                int id = 0;
                for (var n : new BigDecimal[]{max, max, max.negate()}) {
                    add.setInt(1, ++id);
                    add.setBigDecimal(2, n);
                    check(add.executeUpdate() == 1);
                    if (id == 2) {
                        failedExecution(pair, "NUMERIC_OVERFLOW");
                        failedExecution(sum, "NUMERIC_OVERFLOW");
                        Form.COUNT.expect(count, 2, null);
                    } else {
                        Form.BOTH.expect(pair, id, max, 3);
                        Form.SUM.expect(sum, id, max, 3);
                    }
                }
                c.rollback();
            }
        }
    }

    static void run(int port) throws SQLException {
        try (var c = connect(port, 11, DATE | DECIMAL); var ddl = c.createStatement()) {
            c.setAutoCommit(false);
            ddl.executeUpdate("create table app.summary_ledger(id number primary key,amount number(9,2),due date)");
            try (var reader = connect(port, 11, 0)) {
                visibility(c, reader);
            }
            for (int version = 8; version <= 10; version++) {
                try (var old = connect(port, version)) { profile(old, 0); }
            }
            for (int mode : new int[]{DATE | DECIMAL, 0, DATE, DECIMAL}) {
                try (var reader = connect(port, 11, mode)) {
                    profile(reader, mode);
                    combined(reader, mode, 1);
                    combined(reader, mode, 2);
                }
            }
            wide(c);
        }
        System.out.println("OK JDBC v8–v11, сводка, типы, границы, повторы и две сессии");
    }

    static void legacy(int port) throws SQLException {
        for (int version : new int[]{6, 7}) {
            try (var c = connect(port, version); var ddl = c.createStatement()) {
                String name = "app.summary_old" + version;
                ddl.executeUpdate("create table " + name + "(id number primary key,count number,sum number,amount number)");
                for (Form f : Form.values()) refused(c, f, " from " + name, "SYNTAX");
                try (var rs = ddl.executeQuery("select count,sum from " + name)) {
                    check(rs.getMetaData().getColumnCount() == 2 && !rs.next());
                }
            }
        }
    }
}
