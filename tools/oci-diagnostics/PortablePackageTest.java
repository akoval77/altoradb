package org.altoradb.jdbc;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.file.Path;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.HexFormat;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.StockSearchServerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;

/** Separate C sessions publish and call the package. JDBC provides the reference. */
public final class PortablePackageTest {
    private static final String COMPILE = "alter package altora.stock_search compile body";
    private static final String INVALID = "BODY INVALID UNKNOWN_NAME 9 14";
    private static final String CHANGED = BODY.replace("v_qty > 0", "v_qty >= 0");
    private static String stage = "START";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static void seed(int port) throws SQLException {
        stage = "JDBC SEED";
        try (var setup = connect(port, 12); var statement = setup.createStatement()) {
            setup.setAutoCommit(false);
            statement.execute("create table altora.stock (id number, qty number)");
            for (String row : new String[]{"1,0", "2,null", "3,7", "4,1", "4,2"}) {
                check(statement.executeUpdate("insert into altora.stock values (" + row + ")") == 1);
            }
            setup.commit();
        }
        System.out.println("JDBC COMMIT OK");
    }

    private record Client(Process client, BufferedReader replies) {
        void expect(String expected) throws Exception {
            var line = new FutureTask<String>(replies::readLine);
            var thread = new Thread(line);
            thread.setDaemon(true);
            thread.start();
            check(expected.equals(line.get(10, TimeUnit.SECONDS)));
        }

        void command(String command, String expected) throws Exception {
            var input = client.getOutputStream();
            input.write((command + "\n").getBytes(US_ASCII));
            input.flush();
            expect(expected);
        }

        void prepare() throws Exception {
            command("PREPARE", "PREPARE OK 32767");
        }

        void release() throws Exception {
            command("RELEASE", "RELEASE OK");
        }

        void send(String step, String sql, String expected) throws Exception {
            byte[] text = sql.getBytes(UTF_8);
            stage = step + " " + text.length;
            var input = client.getOutputStream();
            input.write((text.length + "\n").getBytes(US_ASCII));
            input.write(text);
            input.flush();
            String message = "G " + text.length + " " + expected;
            expect(message);
            System.out.println(message);
        }
    }

    private static void changed(Connection observer, String step) throws SQLException {
        stage = step;
        try (var fresh = observer.prepareCall(CALL)) {
            register(fresh);
            search(fresh, 4L, 1L, "найден");
        }
        System.out.println(step + " OK");
    }

    private static void signature(Connection observer) throws SQLException {
        stage = "JDBC ARGUMENTS";
        try (var s = observer.createStatement();
             var rows = s.executeQuery("select object_name, argument_name, data_type, data_length " +
                     "from user_arguments where package_name='STOCK_SEARCH' order by position")) {
            for (String name : new String[]{"P_LAST", "P_ID", "P_STATUS"}) {
                check(rows.next() && "FIRST_AVAILABLE".equals(rows.getString(1)));
                check(name.equals(rows.getString(2)));
                boolean text = name.equals("P_STATUS");
                check((text ? "VARCHAR2" : "NUMBER").equals(rows.getString(3)));
                long width = rows.getLong(4);
                boolean missing = rows.wasNull();
                check(text ? !missing && width == 16 : missing);
            }
            check(!rows.next());
        }
    }

    private static void compare(Client reader, CallableStatement call, Long last,
                                Long expected, String status) throws Exception {
        search(call, last, expected, status);
        long id = call.getLong(2);
        boolean missing = call.wasNull();
        String value = call.getString(3);
        boolean nullStatus = call.wasNull();
        byte[] bytes = nullStatus ? new byte[0] : value.getBytes(UTF_8);
        String result = "SEARCH OK " + (missing ? "1 0 " : "0 8 ") + id
                + (nullStatus ? " 1 " : " 0 ") + bytes.length
                + (bytes.length == 0 ? "" : " " + HexFormat.of().formatHex(bytes));
        reader.command("SEARCH " + (last == null ? "NULL" : last), result);
    }

    private static void repeated(Client reader, Connection observer, CallableStatement call)
            throws Exception {
        stage = "P4 REUSE";
        compare(reader, call, 4L, 3L, "найден");
        compare(reader, call, 2L, null, "нет");
        compare(reader, call, null, null, "нет");
        compare(reader, call, 4L, 3L, "найден");
        try (var s = observer.createStatement()) {
            String remove = "delete from altora.stock where id=2";
            String restore = "insert into altora.stock values (2,null)";
            stage = "P4 DELETE";
            check(s.executeUpdate(remove) == 1);
            observer.commit();
            compare(reader, call, 4L, null, "пропуск");

            stage = "P4 DUPLICATE";
            check(s.executeUpdate(restore) == 1);
            check(s.executeUpdate("insert into altora.stock values (2,1)") == 1);
            observer.commit();
            compare(reader, call, 4L, null, "дубль");

            stage = "P4 RESTORE";
            check(s.executeUpdate(remove) == 2);
            check(s.executeUpdate(restore) == 1);
            observer.commit();
            compare(reader, call, 4L, 3L, "найден");
        }
        System.out.println("P4 REUSE OK");
    }

    private static void limit(Client reader) throws Exception {
        stage = "C PLAN LIMIT";
        for (int i = 0; i < 16; i++) reader.prepare();
        reader.command("PREPARE", "REJECTED STATEMENT_LIMIT");
        reader.release();
        reader.prepare();
        for (int i = 0; i < 16; i++) reader.release();
        System.out.println("C STATEMENT_LIMIT OK");
    }

    private static void publish(int port, Client writer, Client reader) throws Exception {
        stage = "JDBC OBSERVER";
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            writer.send("SPECIFICATION", SPEC, "SPECIFICATION VALID");
            writer.send("BAD BODY", BODY.replace("select qty", "select missing_qty"), INVALID);
            writer.send("COMPILE INVALID", COMPILE, INVALID);
            writer.send("DUPLICATE", SPEC, "REJECTED PACKAGE_EXISTS");

            stage = "C INVALID";
            reader.command("PREPARE", "REJECTED INVALID_PACKAGE");
            System.out.println("C INVALID_PACKAGE");
            stage = "JDBC INVALID";
            try {
                observer.prepareCall(CALL).close();
                throw new AssertionError();
            } catch (V6Session.ServerError e) {
                check("INVALID_PACKAGE".equals(e.code()));
            }
            System.out.println("JDBC INVALID_PACKAGE");

            writer.send("REPAIR", BODY, "BODY VALID");
            writer.send("COMPILE VALID", COMPILE, "BODY VALID");
            signature(observer);
            stage = "C PREPARE";
            reader.prepare();
            stage = "JDBC FIRST";
            try (var call = observer.prepareCall(CALL)) {
                register(call);
                repeated(reader, observer, call);
                reader.release();
                writer.send("REPLACE", CHANGED, "BODY VALID");
                stage = "JDBC STALE";
                stale(call);
                System.out.println("JDBC STALE_PACKAGE");
            }
            changed(observer, "JDBC REPREPARE");
        }
    }

    @FunctionalInterface
    private interface Scenario {
        void run(Client client) throws Exception;
    }

    private static void client(String executable, int port, boolean enabled, Scenario scenario)
            throws Exception {
        stage = enabled ? "H ENABLED" : "H DISABLED";
        Process process = new ProcessBuilder(executable, Integer.toString(port))
                .redirectError(ProcessBuilder.Redirect.DISCARD).start();
        try {
            var replies = new BufferedReader(new InputStreamReader(process.getInputStream(), US_ASCII));
            var client = new Client(process, replies);
            String hello = enabled ? "H OK" : "H BAD_VERSION";
            client.expect(hello);
            System.out.println(hello);
            if (enabled) {
                scenario.run(client);
                stage = "EOF";
                process.getOutputStream().close();
            }
            check(process.waitFor(10, TimeUnit.SECONDS));
            check(process.exitValue() == (enabled ? 0 : 1));
            check(replies.readLine() == null);
        } finally {
            if (process.isAlive()) process.destroyForcibly().waitFor();
        }
    }

    private static void run(String server, String publisher, String caller, String db)
            throws Exception {
        stage = "DISABLED";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory"),
                port -> client(publisher, port, false, null));
        stage = "CREATE";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db,
                "--allow-package-ddl", "--package-dictionary"), port -> {
            seed(port);
            client(publisher, port, true, writer ->
                    client(caller, port, true, reader -> publish(port, writer, reader)));
            client(caller, port, true, PortablePackageTest::limit);
        });
        stage = "OPEN";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--open-typed", db,
                "--allow-package-ddl", "--package-dictionary"), port -> {
            try (var observer = connect(port, 12)) {
                observer.setAutoCommit(false);
                changed(observer, "JDBC REOPEN");
            }
        });
    }

    public static void main(String[] args) {
        try {
            check(args.length == 4);
            run(args[0], args[1], args[2], Path.of(args[3]).toAbsolutePath().toString());
            System.out.println("PASS P4");
        } catch (Exception | AssertionError failure) {
            // Keep SQL, result cells, paths and session details out of reports.
            System.err.println("FAIL P4 " + stage);
            System.exit(1);
        }
    }
}
