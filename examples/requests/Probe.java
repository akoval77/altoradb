import java.math.BigDecimal;
import java.sql.DriverManager;
import java.util.Properties;

/** External acceptance client. Never shipped in the application archive. */
public final class Probe {
    public static void main(String[] args) {
        var props = new Properties();
        props.setProperty("protocolVersion", "11");
        props.setProperty("protocolExtensions", "1536");
        try (var db = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + args[0], props)) {
            db.setAutoCommit(false);
            if (args[1].equals("read")) {
                try (var s = db.prepareStatement("select amount from app.requests where id = ? order by id")) {
                    s.setLong(1, 3);
                    try (var rows = s.executeQuery()) {
                        if (!rows.next() || !new BigDecimal(args[2]).equals(rows.getBigDecimal(1))
                                || rows.next()) throw new AssertionError();
                    }
                }
                try (var s = db.prepareStatement("select count(*), sum(amount) from app.requests");
                     var rows = s.executeQuery()) {
                    var expected = new BigDecimal("240.49").add(new BigDecimal(args[2]));
                    if (!rows.next() || rows.getLong(1) != 3 || !expected.equals(rows.getBigDecimal(2))
                            || rows.next()) throw new AssertionError();
                }
                System.out.println("READ");
            } else {
                try (var s = db.prepareStatement("update app.requests set amount = ? where id = ?")) {
                    s.setBigDecimal(1, new BigDecimal(args[2]));
                    s.setLong(2, 3);
                    if (s.executeUpdate() != 1) throw new AssertionError();
                    System.out.println("PENDING");
                    System.out.flush();
                    int action = System.in.read();
                    if (action == 'C') db.commit();
                    else if (action == 'R') db.rollback();
                    else throw new AssertionError();
                    System.out.println("DONE");
                }
            }
        } catch (Exception | AssertionError failure) {
            System.err.println("External JDBC check failed");
            System.exit(1);
        }
    }
}
