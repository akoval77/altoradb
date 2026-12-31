import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DriverManager;
import java.sql.ResultSetMetaData;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Properties;
import java.util.Set;

import org.altoradb.jdbc.V6Session;

import static java.sql.ResultSetMetaData.columnNoNulls;
import static java.sql.ResultSetMetaData.columnNullable;

/** ALT-130. The other client reads the same database while update waits for COMMIT. */
public final class LedgerJdbc {
    private static final BigDecimal ORIGINAL = new BigDecimal("-12.31");
    private static final BigDecimal CHANGED = new BigDecimal("7.25");
    private static final LocalDateTime LEAP = LocalDateTime.of(2024, 2, 29, 23, 59, 59);
    private static String stage = "arguments";

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError();
    }

    private static Connection connect(int port, String version) throws SQLException {
        var options = new Properties();
        options.setProperty("protocolVersion", version);
        return DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
    }

    private static void reject(int port, String version) throws SQLException {
        stage = "reject H" + version;
        Connection unexpected;
        try {
            unexpected = connect(port, version);
        } catch (V6Session.ServerError e) {
            check("BAD_VERSION".equals(e.code()));
            return;
        }
        unexpected.close();
        throw new AssertionError();
    }

    private static void field(ResultSetMetaData md, int i, String name, int type, String typeName,
                              Class<?> javaType, int precision, int scale, int nullable) throws SQLException {
        check(name.equals(md.getColumnName(i)) && name.equals(md.getColumnLabel(i)));
        check(md.getColumnType(i) == type && typeName.equals(md.getColumnTypeName(i)));
        check(javaType.getName().equals(md.getColumnClassName(i)));
        check(md.getPrecision(i) == precision && md.getScale(i) == scale && md.isNullable(i) == nullable);
    }

    private static void read(Statement s, boolean changed, String phase) throws SQLException {
        stage = phase + " query";
        s.setFetchSize(3);
        try (var rows = s.executeQuery("select * from ledger order by id")) {
            stage = phase + " metadata";
            var md = rows.getMetaData();
            check(md.getColumnCount() == 3);
            field(md, 1, "ID", Types.NUMERIC, "NUMBER", BigDecimal.class, 19, 0, columnNoNulls);
            field(md, 2, "AMOUNT", Types.NUMERIC, "NUMBER", BigDecimal.class, 5, 2, columnNullable);
            field(md, 3, "D", Types.TIMESTAMP, "DATE", LocalDateTime.class, 19, 0, columnNullable);
            stage = phase + " rows";
            for (int id = 1; id <= 10; id++) {
                check(rows.next() && rows.getInt(1) == id && !rows.wasNull());
                if (id == 10) {
                    check(rows.getBigDecimal(2) == null && rows.wasNull());
                    check(rows.getObject(3, LocalDateTime.class) == null && rows.wasNull());
                } else {
                    var amount = changed && id == 1 ? CHANGED : ORIGINAL;
                    check(amount.equals(rows.getBigDecimal(2)) && !rows.wasNull());
                    check(LEAP.equals(rows.getObject(3, LocalDateTime.class)) && !rows.wasNull());
                }
            }
            check(!rows.next());
        }
    }

    private static void seed(Connection c, Statement s) throws SQLException {
        stage = "create";
        s.execute("create table ledger(id number primary key, amount number(5,2), d date)");
        stage = "insert";
        c.setAutoCommit(false);
        for (int id = 1; id <= 9; id++) {
            check(s.executeUpdate("insert into ledger values(" + id + ",cast(-12.305 as number(5,2)),"
                    + "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS'))") == 1);
        }
        check(s.executeUpdate("insert into ledger values(10,null,null)") == 1);
        stage = "seed commit";
        c.commit();
        read(s, false, "seed");
    }

    private static void update(Connection c, Statement s) throws SQLException, IOException {
        read(s, false, "before");
        stage = "update";
        c.setAutoCommit(false);
        check(s.executeUpdate("update ledger set amount=cast(7.25 as number(5,2)) where id=1") == 1);
        read(s, true, "local");
        stage = "commit signal";
        System.out.println("PENDING");
        System.out.flush();
        var input = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.US_ASCII));
        check("COMMIT".equals(input.readLine()));
        stage = "update commit";
        c.commit();
        read(s, true, "committed");
    }

    public static void main(String[] args) {
        try {
            check(args.length == 2 && args[0].matches("[0-9]{1,5}"));
            int port = Integer.parseInt(args[0]);
            String mode = args[1];
            check(port > 0 && port <= 65535 && Set.of("seed", "update", "verify", "reject").contains(mode));
            if (mode.equals("reject")) {
                reject(port, "8");
            } else {
                reject(port, "6");
                reject(port, "7");
                stage = "connect H8";
                try (var c = connect(port, "8"); var s = c.createStatement()) {
                    switch (mode) {
                        case "seed" -> seed(c, s);
                        case "update" -> update(c, s);
                        case "verify" -> read(s, true, "reopened");
                        default -> throw new AssertionError();
                    }
                    stage = "close";
                }
            }
            System.out.println("PASS JDBC " + mode);
        } catch (Exception | AssertionError e) {
            System.err.println("FAIL JDBC " + stage);
            System.exit(1);
        }
    }
}
