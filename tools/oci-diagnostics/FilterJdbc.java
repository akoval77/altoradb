import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Properties;
import org.altoradb.jdbc.V6Session;

public final class FilterJdbc {
    private static final LocalDateTime MIDNIGHT = LocalDateTime.of(2000, 3, 1, 0, 0);
    private static final LocalDateTime BEFORE = MIDNIGHT.minusSeconds(1);
    private static final LocalDateTime LATER = MIDNIGHT.plusSeconds(1);

    private enum State { INITIAL, UPDATED, BEFORE_ROLLBACK, DELETED }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static void bind(PreparedStatement p, int index, LocalDateTime value) throws SQLException {
        if (value == null) p.setNull(index, Types.TIMESTAMP);
        else p.setObject(index, value, Types.TIMESTAMP);
    }

    private static void signal(String marker, String command) throws Exception {
        System.out.println(marker);
        System.out.flush();
        var input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        check(command.equals(input.readLine()));
    }

    private static void seed(Connection c) throws SQLException {
        try (var ddl = c.createStatement()) {
            check(ddl.executeUpdate("create table events(id number primary key, stamp date)") == 0);
        }
        try (var add = c.prepareStatement("insert into events values (?, ?)")) {
            int id = 0;
            for (var stamp : new LocalDateTime[]{BEFORE, BEFORE, MIDNIGHT, MIDNIGHT, null, LATER}) {
                add.setInt(1, ++id);
                bind(add, 2, stamp);
                check(add.executeUpdate() == 1);
            }
        }
        c.commit();
    }

    private static void ids(ResultSet r, int... expected) throws SQLException {
        for (int id : expected) check(r.next() && r.getInt(1) == id && !r.wasNull());
        check(!r.next());
    }

    private static void filter(PreparedStatement p, LocalDateTime stamp, int... expected) throws SQLException {
        bind(p, 1, stamp);
        try (var r = p.executeQuery()) { ids(r, expected); }
    }

    private static void verify(Connection c, PreparedStatement p, State state) throws SQLException {
        filter(p, null);
        filter(p, LATER, 6);
        switch (state) {
            case INITIAL -> { filter(p, BEFORE, 1, 2); filter(p, MIDNIGHT, 3, 4); }
            case UPDATED -> { filter(p, BEFORE); filter(p, MIDNIGHT, 1, 2, 3, 4); }
            case BEFORE_ROLLBACK -> { filter(p, BEFORE, 1, 2, 3, 4); filter(p, MIDNIGHT); }
            case DELETED -> { filter(p, BEFORE); filter(p, MIDNIGHT); }
        }
        try (var all = c.prepareStatement("select id, stamp from events order by id");
             var r = all.executeQuery()) {
            for (int id = state == State.DELETED ? 5 : 1; id <= 6; id++) {
                check(r.next() && r.getInt(1) == id);
                var date = r.getObject(2, LocalDateTime.class);
                if (id == 5) check(date == null && r.wasNull());
                else if (id == 6) check(LATER.equals(date));
                else if (state == State.UPDATED || state == State.INITIAL && id > 2) check(MIDNIGHT.equals(date));
                else check(BEFORE.equals(date));
            }
            check(!r.next());
        }
    }

    private static void write(Connection c, PreparedStatement p, boolean rollback) throws Exception {
        var start = rollback ? State.UPDATED : State.INITIAL;
        verify(c, p, start);
        try (var move = c.prepareStatement("update events set stamp = ? where stamp = ?")) {
            bind(move, 1, rollback ? BEFORE : MIDNIGHT);
            bind(move, 2, null);
            check(move.executeUpdate() == 0);
            bind(move, 2, rollback ? MIDNIGHT : BEFORE);
            check(move.executeUpdate() == (rollback ? 4 : 2));
        }
        verify(c, p, rollback ? State.BEFORE_ROLLBACK : State.UPDATED);
        if (rollback) c.rollback();
        else {
            signal("PENDING", "COMMIT");
            c.commit();
        }
        verify(c, p, State.UPDATED);
    }

    private static void run(Connection c, String mode) throws Exception {
        c.setAutoCommit(false);
        if (mode.equals("seed")) seed(c);
        try (var p = c.prepareStatement("select id from events where stamp = ? order by id")) {
            p.setFetchSize(2);
            switch (mode) {
                case "seed" -> verify(c, p, State.INITIAL);
                case "write", "rollback" -> write(c, p, mode.equals("rollback"));
                case "snapshot" -> {
                    verify(c, p, State.UPDATED);
                    bind(p, 1, MIDNIGHT);
                    try (var r = p.executeQuery()) {
                        signal("SNAPSHOT", "READ");
                        ids(r, 1, 2, 3, 4);
                    }
                    verify(c, p, State.DELETED);
                }
                case "verify" -> verify(c, p, State.DELETED);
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
            System.err.println("JDBC filter check failed: " + failure.getClass().getSimpleName());
            System.exit(1);
        }
    }
}
