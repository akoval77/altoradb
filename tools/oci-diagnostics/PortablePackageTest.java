package org.altoradb.jdbc;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.StockSearchServerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;

/** Package DDL goes through one C process. JDBC owns the fixture and all calls. */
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

    private record Publisher(Process client, BufferedReader replies) {
        void expect(String expected) throws Exception {
            var line = new FutureTask<String>(replies::readLine);
            var thread = new Thread(line);
            thread.setDaemon(true);
            thread.start();
            check(expected.equals(line.get(10, TimeUnit.SECONDS)));
            System.out.println(expected);
        }

        void send(String step, String sql, String expected) throws Exception {
            byte[] text = sql.getBytes(UTF_8);
            stage = step + " " + text.length;
            var input = client.getOutputStream();
            input.write((text.length + "\n").getBytes(US_ASCII));
            input.write(text);
            input.flush();
            expect("G " + text.length + " " + expected);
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

    private static void publish(int port, Publisher writer) throws Exception {
        stage = "JDBC OBSERVER";
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            writer.send("SPECIFICATION", SPEC, "SPECIFICATION VALID");
            writer.send("BAD BODY", BODY.replace("select qty", "select missing_qty"), INVALID);
            writer.send("COMPILE INVALID", COMPILE, INVALID);
            writer.send("DUPLICATE", SPEC, "REJECTED PACKAGE_EXISTS");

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
            stage = "JDBC FIRST";
            try (var call = observer.prepareCall(CALL)) {
                register(call);
                search(call, 4L, 3L, "найден");
                System.out.println("JDBC FIRST OK");
                writer.send("REPLACE", CHANGED, "BODY VALID");
                stage = "JDBC STALE";
                stale(call);
                System.out.println("JDBC STALE_PACKAGE");
            }
            changed(observer, "JDBC REPREPARE");
        }
    }

    private static void client(String executable, int port, boolean enabled) throws Exception {
        stage = enabled ? "H ENABLED" : "H DISABLED";
        Process process = new ProcessBuilder(executable, Integer.toString(port))
                .redirectError(ProcessBuilder.Redirect.DISCARD).start();
        try {
            var replies = new BufferedReader(new InputStreamReader(process.getInputStream(), US_ASCII));
            var writer = new Publisher(process, replies);
            writer.expect(enabled ? "H OK" : "H BAD_VERSION");
            if (enabled) {
                publish(port, writer);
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

    private static void run(String server, String executable, String db) throws Exception {
        stage = "DISABLED";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory"),
                port -> client(executable, port, false));
        stage = "CREATE";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db,
                "--allow-package-ddl"), port -> {
            seed(port);
            client(executable, port, true);
        });
        stage = "OPEN";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--open-typed", db,
                "--allow-package-ddl"), port -> {
            try (var observer = connect(port, 12)) {
                observer.setAutoCommit(false);
                changed(observer, "JDBC REOPEN");
            }
        });
    }

    public static void main(String[] args) {
        try {
            check(args.length == 3);
            run(args[0], args[1], Path.of(args[2]).toAbsolutePath().toString());
            System.out.println("PASS P4");
        } catch (Exception | AssertionError failure) {
            // Keep SQL, result cells, paths and session details out of reports.
            System.err.println("FAIL P4 " + stage);
            System.exit(1);
        }
    }
}
