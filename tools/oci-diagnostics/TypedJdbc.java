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

/** Two clients take turns writing distinct pairs on one disk database. */
public final class TypedJdbc {
    private final boolean decimal;
    private final String table;
    private final String column;
    private final Object[] seeded;
    private final Object[] afterJdbc;
    private final Object[] afterOci;

    private TypedJdbc(boolean decimal) {
        this.decimal = decimal;
        table = decimal ? "entries" : "events";
        column = decimal ? "amount" : "stamp";
        Object initial = decimal ? new BigDecimal("7.25") : LocalDateTime.of(2000, 2, 29, 12, 34, 56);
        Object jdbc = decimal ? new BigDecimal("-12.31") : LocalDateTime.of(2024, 2, 29, 23, 59, 59);
        Object oci = decimal ? new BigDecimal("99.99") : LocalDateTime.of(2025, 1, 1, 0, 0, 1);
        seeded = new Object[]{null, initial, null, initial};
        afterJdbc = new Object[]{jdbc, null, null, initial};
        afterOci = new Object[]{jdbc, null, oci, null};
    }

    private static String stage = "arguments";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private Connection connect(int port) throws SQLException {
        var options = new Properties();
        options.setProperty("protocolVersion", decimal ? "10" : "9");
        return DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
    }

    private void reject(int port) throws SQLException {
        stage = "reject profile";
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
        boolean amount = name.equals("AMOUNT");
        check(md.getPrecision(i) == (amount ? 5 : 19) && md.getScale(i) == (amount ? 2 : 0));
        check(md.isNullable(i) == nullable);
    }

    private void rows(ResultSet result, Object[] expected) throws SQLException {
        stage = "metadata";
        var md = result.getMetaData();
        check(md.getColumnCount() == 2);
        field(md, 1, "ID", Types.NUMERIC, "NUMBER", BigDecimal.class, columnNoNulls);
        if (decimal) {
            field(md, 2, "AMOUNT", Types.NUMERIC, "NUMBER", BigDecimal.class, columnNullable);
        } else {
            field(md, 2, "STAMP", Types.TIMESTAMP, "DATE", LocalDateTime.class, columnNullable);
        }
        stage = "rows";
        for (int id = 1; id <= expected.length; id++) {
            check(result.next() && result.getInt(1) == id && !result.wasNull());
            var stamp = expected[id - 1];
            Object actual = decimal ? result.getBigDecimal(2) : result.getObject(2, LocalDateTime.class);
            check(Objects.equals(stamp, actual)
                    && result.wasNull() == (stamp == null));
        }
        check(!result.next());
    }

    private void read(PreparedStatement query, Object[] expected) throws SQLException {
        stage = "query";
        try (var result = query.executeQuery()) {
            rows(result, expected);
        }
    }

    private void bind(PreparedStatement statement, int index, Object stamp) throws SQLException {
        if (stamp == null) statement.setNull(index, decimal ? Types.NUMERIC : Types.TIMESTAMP);
        else if (decimal) statement.setBigDecimal(index, (BigDecimal) stamp);
        else statement.setObject(index, stamp, Types.TIMESTAMP);
    }

    private void seed(Connection c) throws SQLException {
        stage = "create";
        try (var ddl = c.createStatement()) {
            check(ddl.executeUpdate("create table " + table + "(id number primary key, "
                    + column + (decimal ? " number(5,2))" : " date)")) == 0);
        }
        stage = "insert";
        try (var add = c.prepareStatement("insert into " + table + " values (?, ?)")) {
            for (int id = 1; id <= seeded.length; id++) {
                add.setInt(1, id);
                bind(add, 2, seeded[id - 1]);
                check(add.executeUpdate() == 1 && add.getUpdateCount() == 1);
            }
        }
        stage = "seed commit";
        c.commit();
    }

    private void update(Connection c, PreparedStatement query, boolean restore) throws SQLException {
        Object[] target = restore ? seeded : afterJdbc;
        stage = "update";
        try (var change = c.prepareStatement("update " + table + " set " + column + " = ? where id = ?")) {
            if (decimal) {
                change.setBigDecimal(1, new BigDecimal("999.995"));
                change.setInt(2, 1);
                try {
                    change.executeUpdate();
                    throw new AssertionError();
                } catch (V6Session.ServerError error) {
                    check(error.code().equals("NUMERIC_OVERFLOW"));
                }
                read(query, restore ? afterJdbc : seeded);
            }
            for (int id = 1; id <= 2; id++) {
                if (decimal && !restore && id == 1) {
                    change.setBigDecimal(1, new BigDecimal("-12.305"));
                } else {
                    bind(change, 1, target[id - 1]);
                }
                change.setInt(2, id);
                check(change.executeUpdate() == 1 && change.getUpdateCount() == 1);
            }
        }
    }

    private void run(Connection c, String mode) throws SQLException, IOException {
        c.setAutoCommit(false);
        check(!c.getAutoCommit());
        if (mode.equals("seed")) seed(c);
        stage = "prepare";
        try (var query = c.prepareStatement("select * from " + table + " order by id")) {
            query.setFetchSize(2);
            switch (mode) {
                case "seed" -> read(query, seeded);
                case "write" -> {
                    read(query, seeded);
                    update(c, query, false);
                    read(query, afterJdbc);
                    signal("PENDING", "COMMIT");
                    stage = "commit";
                    c.commit();
                    read(query, afterJdbc);
                }
                case "rollback" -> {
                    read(query, afterJdbc);
                    update(c, query, true);
                    read(query, seeded);
                    stage = "rollback";
                    c.rollback();
                    read(query, afterJdbc);
                }
                case "snapshot" -> {
                    read(query, afterJdbc);
                    stage = "snapshot";
                    try (var snapshot = query.executeQuery()) {
                        signal("SNAPSHOT", "READ");
                        rows(snapshot, afterJdbc);
                    }
                    read(query, afterOci);
                }
                case "verify-b" -> read(query, afterJdbc);
                case "verify" -> read(query, afterOci);
                default -> throw new AssertionError();
            }
            stage = "close";
        }
    }

    public static void main(String[] args) {
        try {
            check(args.length == 3 && args[0].matches("[0-9]{1,5}"));
            int port = Integer.parseInt(args[0]);
            String mode = args[1];
            check(Set.of("9", "10").contains(args[2]));
            var test = new TypedJdbc(args[2].equals("10"));
            check(port > 0 && port <= 65535);
            if (mode.equals("reject")) {
                test.reject(port);
            } else {
                check(Set.of("seed", "write", "rollback", "snapshot", "verify-b", "verify").contains(mode));
                stage = "connect";
                try (var c = test.connect(port)) {
                    test.run(c, mode);
                }
            }
            System.out.println("PASS JDBC " + mode);
        } catch (Exception | AssertionError e) {
            System.err.println("FAIL JDBC " + stage);
            System.exit(1);
        }
    }
}
