import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Properties;
import org.altoradb.jdbc.V6Session;

/** The filter uses the original scale even when the assignment rounds to a cent. */
public final class AmountJdbc {
    private static final BigDecimal NEGATIVE = new BigDecimal("-1.234");
    private static final BigDecimal POSITIVE = new BigDecimal("0.009");
    private record State(int[] keys, String[] prices, int[] aboveNegative, int[] abovePositive) {}

    private static final int[] ALL = {1, 2, 3, 4, 5, 6};
    private static final int[] MATCHES = {2, 3, 4, 6};
    private static final State INITIAL = new State(ALL,
            new String[]{"-1.24", "-1.23", "-1.23", "0.01", null, "9.99"}, MATCHES, new int[]{4, 6});
    private static final State UPDATED = new State(ALL,
            new String[]{"-1.24", "-1.23", "-1.23", "-1.23", null, "-1.23"}, MATCHES, new int[0]);
    private static final State TEMPORARY = new State(ALL,
            new String[]{"-1.24", "0.01", "0.01", "0.01", null, "0.01"}, MATCHES, MATCHES);
    private static final State DELETED = new State(new int[]{1, 5},
            new String[]{"-1.24", null}, new int[0], new int[0]);

    private static void seed(Connection c) throws SQLException {
        try (var ddl = c.createStatement()) {
            check(ddl.executeUpdate("create table amounts(id number primary key, price number(5,2))") == 0);
        }
        try (var add = c.prepareStatement("insert into amounts values (?, ?)")) {
            for (int i = 0; i < INITIAL.prices.length; i++) {
                add.setInt(1, i + 1);
                if (INITIAL.prices[i] == null) add.setNull(2, Types.NUMERIC);
                else add.setBigDecimal(2, new BigDecimal(INITIAL.prices[i]));
                check(add.executeUpdate() == 1);
            }
        }
        c.commit();
    }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static void signal(String marker, String command) throws Exception {
        System.out.println(marker);
        System.out.flush();
        var in = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        check(command.equals(in.readLine()));
    }

    private static void ids(ResultSet r, int... keys) throws SQLException {
        for (int key : keys) check(r.next() && r.getInt(1) == key && !r.wasNull());
        check(!r.next());
    }

    private static void filter(PreparedStatement q, BigDecimal x, int... keys) throws SQLException {
        if (x == null) q.setNull(1, Types.NUMERIC);
        else q.setBigDecimal(1, x);
        try (var r = q.executeQuery()) { ids(r, keys); }
    }

    private static void verify(Connection c, PreparedStatement q, State expected) throws SQLException {
        filter(q, null);
        filter(q, NEGATIVE, expected.aboveNegative);
        filter(q, POSITIVE, expected.abovePositive);

        try (var all = c.prepareStatement("select id, price from amounts order by id");
             var r = all.executeQuery()) {
            var md = r.getMetaData();
            check(md.getPrecision(2) == 5 && md.getScale(2) == 2);
            for (int i = 0; i < expected.prices.length; i++) {
                check(r.next() && r.getInt(1) == expected.keys[i]);
                var value = r.getBigDecimal(2);
                if (expected.prices[i] == null) check(value == null && r.wasNull());
                else check(new BigDecimal(expected.prices[i]).equals(value));
            }
            check(!r.next());
        }
    }

    private static void write(Connection c, PreparedStatement q, boolean rollback) throws Exception {
        verify(c, q, rollback ? UPDATED : INITIAL);
        try (var update = c.prepareStatement("update amounts set price = ? where price > ?")) {
            update.setBigDecimal(1, rollback ? POSITIVE : NEGATIVE);
            update.setNull(2, Types.NUMERIC);
            check(update.executeUpdate() == 0);
            update.setBigDecimal(2, NEGATIVE);
            check(update.executeUpdate() == 4);
        }
        verify(c, q, rollback ? TEMPORARY : UPDATED);
        if (rollback) c.rollback();
        else {
            signal("PENDING", "COMMIT");
            c.commit();
        }
        verify(c, q, UPDATED);
    }

    private static void run(Connection c, String mode) throws Exception {
        c.setAutoCommit(false);
        if (mode.equals("seed")) seed(c);
        try (var q = c.prepareStatement("select id from amounts where price > ? order by id")) {
            q.setFetchSize(2);
            switch (mode) {
                case "seed" -> verify(c, q, INITIAL);
                case "write", "rollback" -> write(c, q, mode.equals("rollback"));
                case "snapshot" -> {
                    verify(c, q, UPDATED);
                    q.setBigDecimal(1, NEGATIVE);
                    try (var r = q.executeQuery()) {
                        signal("SNAPSHOT", "READ");
                        ids(r, 2, 3, 4, 6);
                    }
                    verify(c, q, DELETED);
                }
                case "verify" -> verify(c, q, DELETED);
                default -> throw new AssertionError();
            }
        }
    }

    public static void main(String[] args) {
        try {
            check(args.length == 2 && args[0].matches("[0-9]{1,5}"));
            int port = Integer.parseInt(args[0]);
            check(port > 0 && port <= 65535);
            var options = new Properties();
            options.setProperty("protocolVersion", "11");
            options.setProperty("protocolExtensions", "1536");
            boolean reject = args[1].equals("reject");
            Connection session;
            try {
                session = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
            } catch (V6Session.ServerError e) {
                check(reject && "BAD_VERSION".equals(e.code()));
                System.out.println("PASS JDBC reject");
                return;
            }
            try (session) {
                check(!reject);
                run(session, args[1]);
            }
            System.out.println("PASS JDBC " + args[1]);
        } catch (Exception | AssertionError failure) {
            System.err.println("JDBC amount check failed: " + failure.getClass().getSimpleName());
            System.exit(1);
        }
    }
}
