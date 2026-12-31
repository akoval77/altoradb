import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Objects;
import java.util.Properties;
import java.util.Set;

import org.altoradb.jdbc.V6Session;

import static java.sql.ResultSetMetaData.columnNoNulls;
import static java.sql.ResultSetMetaData.columnNullable;

/** ALT-132. JDBC H9 and OCI write separate pairs of nullable DATEs. */
public final class DateJdbc {
    private static final LocalDateTime INITIAL = LocalDateTime.of(2000, 2, 29, 12, 34, 56);
    private static final LocalDateTime JDBC = LocalDateTime.of(2024, 2, 29, 23, 59, 59);
    private static final LocalDateTime OCI = LocalDateTime.of(2025, 1, 1, 0, 0, 1);
    private static final LocalDateTime[] A = {null, INITIAL, null, INITIAL};
    private static final LocalDateTime[] B = {JDBC, null, null, INITIAL};
    private static final LocalDateTime[] C = {JDBC, null, OCI, null};
    private static String stage = "arguments";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static Connection connect(int port) throws SQLException {
        var options = new Properties();
        options.setProperty("protocolVersion", "9");
        return DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
    }

    private static void reject(int port) throws SQLException {
        stage = "reject H9";
        Connection unexpected;
        try {
            unexpected = connect(port);
        } catch (V6Session.ServerError e) {
            check("BAD_VERSION".equals(e.code()));
            return;
        }
        unexpected.close();
        throw new AssertionError();
    }

    private static void signal(String marker, String command) throws IOException {
        stage = "signal";
        System.out.println(marker);
        System.out.flush();
        var input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        check(command.equals(input.readLine()));
    }

    private static void field(ResultSetMetaData md, int i, String name, int type, String typeName,
                              Class<?> javaType, int nullable) throws SQLException {
        check(name.equals(md.getColumnName(i)) && name.equals(md.getColumnLabel(i)));
        check(md.getColumnType(i) == type && typeName.equals(md.getColumnTypeName(i)));
        check(javaType.getName().equals(md.getColumnClassName(i)));
        check(md.getPrecision(i) == 19 && md.getScale(i) == 0 && md.isNullable(i) == nullable);
    }

    private static void rows(ResultSet result, LocalDateTime[] expected) throws SQLException {
        stage = "metadata";
        var md = result.getMetaData();
        check(md.getColumnCount() == 2);
        field(md, 1, "ID", Types.NUMERIC, "NUMBER", BigDecimal.class, columnNoNulls);
        field(md, 2, "STAMP", Types.TIMESTAMP, "DATE", LocalDateTime.class, columnNullable);
        stage = "rows";
        for (int id = 1; id <= expected.length; id++) {
            check(result.next() && result.getInt(1) == id && !result.wasNull());
            var stamp = expected[id - 1];
            check(Objects.equals(stamp, result.getObject(2, LocalDateTime.class))
                    && result.wasNull() == (stamp == null));
        }
        check(!result.next());
    }

    private static void read(PreparedStatement query, LocalDateTime[] expected) throws SQLException {
        stage = "query";
        try (var result = query.executeQuery()) {
            rows(result, expected);
        }
    }

    private static void bind(PreparedStatement statement, int index, LocalDateTime stamp) throws SQLException {
        if (stamp == null) statement.setNull(index, Types.TIMESTAMP);
        else statement.setObject(index, stamp, Types.TIMESTAMP);
    }

    private static void seed(Connection c) throws SQLException {
        stage = "create";
        try (var ddl = c.createStatement()) {
            check(ddl.executeUpdate("create table events(id number primary key, stamp date)") == 0);
        }
        stage = "insert";
        try (var add = c.prepareStatement("insert into events values (?, ?)")) {
            for (int id = 1; id <= A.length; id++) {
                add.setInt(1, id);
                bind(add, 2, A[id - 1]);
                check(add.executeUpdate() == 1 && add.getUpdateCount() == 1);
            }
        }
        stage = "seed commit";
        c.commit();
    }

    private static void update(Connection c, LocalDateTime[] target) throws SQLException {
        stage = "update";
        try (var change = c.prepareStatement("update events set stamp = ? where id = ?")) {
            for (int id = 1; id <= 2; id++) {
                bind(change, 1, target[id - 1]);
                change.setInt(2, id);
                check(change.executeUpdate() == 1 && change.getUpdateCount() == 1);
            }
        }
    }

    private static void run(Connection c, String mode) throws SQLException, IOException {
        c.setAutoCommit(false);
        check(!c.getAutoCommit());
        if (mode.equals("seed")) seed(c);
        stage = "prepare";
        try (var query = c.prepareStatement("select * from events order by id")) {
            query.setFetchSize(2);
            switch (mode) {
                case "seed" -> read(query, A);
                case "write" -> {
                    read(query, A);
                    update(c, B);
                    read(query, B);
                    signal("PENDING", "COMMIT");
                    stage = "commit";
                    c.commit();
                    read(query, B);
                }
                case "rollback" -> {
                    read(query, B);
                    update(c, A);
                    read(query, A);
                    stage = "rollback";
                    c.rollback();
                    read(query, B);
                }
                case "snapshot" -> {
                    read(query, B);
                    stage = "snapshot";
                    try (var snapshot = query.executeQuery()) {
                        signal("SNAPSHOT", "READ");
                        rows(snapshot, B);
                    }
                    read(query, C);
                }
                case "verify-b" -> read(query, B);
                case "verify" -> read(query, C);
                default -> throw new AssertionError();
            }
            stage = "close";
        }
    }

    public static void main(String[] args) {
        try {
            check(args.length == 2 && args[0].matches("[0-9]{1,5}"));
            int port = Integer.parseInt(args[0]);
            String mode = args[1];
            check(port > 0 && port <= 65535);
            if (mode.equals("reject")) {
                reject(port);
            } else {
                check(Set.of("seed", "write", "rollback", "snapshot", "verify-b", "verify").contains(mode));
                stage = "connect H9";
                try (var c = connect(port)) {
                    run(c, mode);
                }
            }
            System.out.println("PASS JDBC " + mode);
        } catch (Exception | AssertionError e) {
            System.err.println("FAIL JDBC " + stage);
            System.exit(1);
        }
    }
}
