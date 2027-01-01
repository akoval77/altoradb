package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Выполнение пакета только через JDBC, без начального снимка каталога. */
final class PackageServerTest {
    private static final String SPEC = """
            CREATE PACKAGE altora.tally AS
              PROCEDURE add_n(x IN NUMBER, total OUT NUMBER);
            END;
            """;
    private static final String BODY = """
            CREATE PACKAGE BODY altora.tally AS
              n NUMBER := 0;
              PROCEDURE add_n(x IN NUMBER, total OUT NUMBER) AS
              BEGIN
                n := n + x;
                total := n;
              END;
            END;
            """;
    private static final String FIX = BODY.replace("CREATE", "CREATE OR REPLACE");
    private static final String CALL = "BEGIN altora.tally.add_n(?, ?); END;";

    @FunctionalInterface
    private interface Step {
        void run() throws SQLException;
    }

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Нарушен контракт пакетов JDBC v12");
    }

    private static void reject(String code, Step step) throws SQLException {
        try {
            step.run();
            throw new AssertionError("Ожидался отказ " + code);
        } catch (V6Session.ServerError e) {
            if (!code.equals(e.code())) throw e;
        }
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null);
    }

    private static void add(CallableStatement call, long delta, long expected) throws SQLException {
        call.setLong(1, delta);
        call.registerOutParameter(2, Types.NUMERIC);
        check(!call.execute());
        check(call.getLong(2) == expected && !call.wasNull());
    }

    private static void visible(Statement s, boolean expected) throws SQLException {
        try (var rows = s.executeQuery("select id from altora.pending")) {
            check(rows.next() == expected);
            if (expected) check(rows.getLong(1) == 1 && !rows.next());
        }
    }

    private static void install(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var s = a.createStatement(); var other = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            ddl(s, "create table altora.pending(id number primary key)");
            ddl(s, SPEC);
            ddl(s, BODY);
            try (var first = a.prepareCall(CALL); var second = b.prepareCall(CALL)) {
                add(first, 3, 3);
                a.rollback();
                add(first, 2, 5);
                add(second, 2, 2);
                check(s.executeUpdate("insert into altora.pending values (1)") == 1);
                var point = a.setSavepoint("S");
                add(first, 1, 6);
                visible(other, false);
                reject("SYNTAX", () -> s.execute("ALTER PACKAGE altora.tally COMPILE BODY extra"));
                visible(other, false);
                a.rollback(point);
                reject("PACKAGE_EXISTS", () -> s.execute(SPEC));
                visible(other, true);
                reject("NO_SAVEPOINT", () -> a.rollback(point));

                check(other.executeUpdate("insert into altora.pending values (2)") == 1);
                reject("WRITE_BUSY", () -> s.execute(FIX));
                b.rollback();
                add(first, 1, 7);
                add(second, 1, 3);

                check(!s.execute(FIX.replace("total OUT", "total IN")));
                var warning = s.getWarnings();
                check(warning != null && warning.getMessage().contains("DIRECTION_MISMATCH"));
                reject("STALE_PACKAGE", () -> add(second, 1, 4));
                reject("INVALID_PACKAGE", () -> a.prepareCall(CALL));
                ddl(s, FIX);
                reject("STALE_PACKAGE", () -> add(first, 1, 8));
            }
            try (var fixed = b.prepareCall(CALL)) {
                add(fixed, 4, 4);
            }
            ddl(s, "ALTER PACKAGE altora.tally COMPILE BODY");
            try (var compiled = a.prepareCall(CALL)) {
                add(compiled, 8, 8);
                add(compiled, 4_294_967_296L, 4_294_967_304L);
                compiled.setNull(1, Types.NUMERIC);
                check(!compiled.execute());
                check(compiled.getLong(2) == 0 && compiled.wasNull());
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-package-");
        try {
            String db = root.resolve("catalog").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), PackageServerTest::install);
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> {
                try (var c = connect(port, 12); var s = c.createStatement(); var call = c.prepareCall(CALL)) {
                    c.setAutoCommit(false);
                    visible(s, true);
                    add(call, 7, 7);
                }
            });
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, пакет, две сессии, транзакции и перезапуск");
    }
}
