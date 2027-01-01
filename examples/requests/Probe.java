import java.math.BigDecimal;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.SQLException;
import java.time.LocalDateTime;
import java.util.Properties;

/** External acceptance client. Never shipped in the application archive. */
public final class Probe {
    private static final LocalDateTime DEADLINE = LocalDateTime.of(2028, 3, 1, 12, 0);
    private static final BigDecimal MINIMUM = new BigDecimal("122.50");

    private static void bind(PreparedStatement statement) throws SQLException {
        statement.setObject(1, DEADLINE);
        statement.setBigDecimal(2, MINIMUM);
    }

    // Only the manual entry can meet the minimum, depending on transaction visibility.
    private static void combined(Connection db, BigDecimal amount) throws SQLException {
        boolean included = amount.compareTo(MINIMUM) >= 0;
        String from = " from app.requests where due <= ? and amount >= ?";
        try (var s = db.prepareStatement("select id, amount, due" + from + " order by id")) {
            bind(s);
            try (var rows = s.executeQuery()) {
                if (included && (!rows.next() || rows.getLong(1) != 3
                        || !amount.equals(rows.getBigDecimal(2))
                        || !DEADLINE.equals(rows.getObject(3, LocalDateTime.class)))) throw new AssertionError();
                if (rows.next()) throw new AssertionError();
            }
        }
        try (var s = db.prepareStatement("select count(*), sum(amount)" + from)) {
            bind(s);
            try (var rows = s.executeQuery()) {
                if (!rows.next() || rows.getLong(1) != (included ? 1 : 0) || rows.wasNull()) throw new AssertionError();
                var total = rows.getBigDecimal(2);
                if (included ? !amount.equals(total) : total != null) throw new AssertionError();
                if (rows.next()) throw new AssertionError();
            }
        }
    }

    private static void read(Connection db, BigDecimal amount) throws SQLException {
        // Opening or editing a snapshot must leave the source a one-table journal.
        try (var tables = db.getMetaData().getTables(null, null, "%", null)) {
            if (!tables.next() || !"APP".equals(tables.getString("TABLE_SCHEM"))
                    || !"REQUESTS".equals(tables.getString("TABLE_NAME"))
                    || tables.next()) throw new AssertionError();
        }
        try (var s = db.prepareStatement("select amount from app.requests where id = ? order by id")) {
            s.setLong(1, 3);
            try (var rows = s.executeQuery()) {
                if (!rows.next() || !amount.equals(rows.getBigDecimal(1))
                        || rows.next()) throw new AssertionError();
            }
        }
        try (var s = db.prepareStatement("select count(*), sum(amount) from app.requests");
             var rows = s.executeQuery()) {
            var expected = new BigDecimal("240.49").add(amount);
            if (!rows.next() || rows.getLong(1) != 3 || !expected.equals(rows.getBigDecimal(2))
                    || rows.next()) throw new AssertionError();
        }
        combined(db, amount);
    }

    public static void main(String[] args) {
        var props = new Properties();
        props.setProperty("protocolVersion", "11");
        props.setProperty("protocolExtensions", "1536");
        try (var db = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + args[0], props)) {
            db.setAutoCommit(false);
            var amount = new BigDecimal(args[2]);
            if (args[1].equals("read")) {
                read(db, amount);
                if (args.length == 4) {
                    System.out.println("OBSERVED");
                    System.out.flush();
                    if (System.in.read() != 'A') throw new AssertionError();
                    read(db, new BigDecimal(args[3]));
                }
                System.out.println("READ");
            } else if (args[1].equals("write")) {
                try (var s = db.prepareStatement("update app.requests set amount = ? where id = ?")) {
                    s.setBigDecimal(1, amount);
                    s.setLong(2, 3);
                    if (s.executeUpdate() != 1) throw new AssertionError();
                    combined(db, amount);
                    System.out.println("PENDING");
                    System.out.flush();
                    int action = System.in.read();
                    // The importer has finished. The writer must still see its own edit.
                    combined(db, amount);
                    if (action == 'C') db.commit();
                    else if (action == 'R') db.rollback();
                    else throw new AssertionError();
                    combined(db, new BigDecimal(args[3]));
                    System.out.println("DONE");
                }
            } else throw new AssertionError();
        } catch (Exception | AssertionError failure) {
            System.err.println("External JDBC check failed");
            System.exit(1);
        }
    }
}
