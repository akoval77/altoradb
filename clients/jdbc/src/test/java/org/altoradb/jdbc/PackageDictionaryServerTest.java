package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.StockSearchServerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;

/** Публикация и чтение одних и тех же частей на двух соединениях ALTORA. */
final class PackageDictionaryServerTest {
    private static final String BAD = BODY.replace("select qty", "select missing_qty");
    private static final String COMPILE = "alter package altora.stock_search compile body";
    private static final String CHANGED = BODY.replace("v_qty > 0", "v_qty >= 0")
            .replace("  procedure", "  n number := 0;\n  procedure")
            .replace("    p_id := null;", """
                        n := n + 1;
                        if n = 1 then dbms_output.put_line('первый'); else dbms_output.put_line('повтор'); end if;
                        p_id := null;""")
            .replace("    end loop;", "    end loop;\n    dbms_output.put_line(p_status);");

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Словарь пакетов JDBC v12");
    }

    private static void ddl(Statement s, String sql, boolean invalid) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0);
        var warning = s.getWarnings();
        if (invalid) {
            check(warning != null && "01000".equals(warning.getSQLState()));
            check("PACKAGE BODY INVALID UNKNOWN_NAME (строка 9, столбец 14)".equals(warning.getMessage()));
        } else {
            check(warning == null);
        }
    }

    private static void row(ResultSet rows, String... expected) throws SQLException {
        check(rows.next() && rows.getMetaData().getColumnCount() == expected.length);
        for (int i = 0; i < expected.length; i++) {
            check(Objects.equals(rows.getString(i + 1), expected[i]));
            check(rows.wasNull() == (expected[i] == null));
        }
    }

    private static String source(String group, String part) {
        return "select * from " + group + "_source where type='" + part + "' order by line";
    }

    private static void read(ResultSet rows, String part, String sql, Statement writer) throws SQLException {
        int number = 0;
        for (String line : sql.split("(?<=\n)")) {
            row(rows, "ALTORA", "STOCK_SEARCH", part, Integer.toString(++number), "1", line);
            if (number == 1 && writer != null) ddl(writer, CHANGED, false);
        }
        check(!rows.next());
    }

    private static void catalog(Statement s, String body, boolean invalid) throws SQLException {
        for (String group : new String[]{"user", "sys.all"}) {
            try (var rows = s.executeQuery("select * from " + group + "_objects order by object_type")) {
                var meta = rows.getMetaData();
                check(meta.getColumnName(1).equals(group.equals("user") ? "SCHEMA_NAME" : "OWNER"));
                check(meta.getPrecision(3) == 12 && meta.getPrecision(4) == 7);
                row(rows, "ALTORA", "STOCK_SEARCH", "PACKAGE", "VALID");
                row(rows, "ALTORA", "STOCK_SEARCH", "PACKAGE BODY", invalid ? "INVALID" : "VALID");
                row(rows, "ALTORA", "STOCK", "TABLE", "VALID");
                check(!rows.next());
            }
            try (var rows = s.executeQuery(source(group, "PACKAGE"))) {
                read(rows, "PACKAGE", SPEC, null);
            }
            try (var rows = s.executeQuery(source(group, "PACKAGE BODY"))) {
                read(rows, "PACKAGE BODY", body, null);
            }
            try (var rows = s.executeQuery("select * from " + group + "_errors")) {
                if (invalid) row(rows, "ALTORA", "STOCK_SEARCH", "PACKAGE BODY", "9", "14", "UNKNOWN_NAME");
                check(!rows.next());
            }
            try (var rows = s.executeQuery("select * from " + group + "_procedures")) {
                row(rows, "ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE");
                check(!rows.next());
            }
            try (var rows = s.executeQuery("select * from " + group + "_arguments order by position")) {
                row(rows, "ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_LAST", "1", "IN", "NUMBER", null);
                row(rows, "ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_ID", "2", "OUT", "NUMBER", null);
                row(rows, "ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_STATUS", "3", "OUT", "VARCHAR2", "16");
                check(!rows.next());
            }
        }
    }

    private static void install(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var s = a.createStatement(); var other = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            ddl(s, "create table altora.stock(id number, qty number)", false);
            for (String values : new String[]{"1,0", "2,null", "3,7", "4,1", "4,2"}) {
                check(s.executeUpdate("insert into altora.stock values (" + values + ")") == 1);
            }
            a.commit();
            ddl(s, SPEC, false);
            ddl(s, BAD, true);
            ddl(s, COMPILE, true);
            catalog(other, BAD, true);
            try {
                b.prepareCall(CALL).close();
                throw new AssertionError("Ожидался INVALID_PACKAGE");
            } catch (V6Session.ServerError e) {
                if (!"INVALID_PACKAGE".equals(e.code())) throw e;
            }
        }
    }

    private static void replace(int port) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var s = a.createStatement(); var writer = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            catalog(s, BAD, true);
            ddl(writer, BODY, false);
            ddl(writer, COMPILE, false);
            catalog(s, BODY, false);
            try (var first = a.prepareCall(CALL); var second = b.prepareCall(CALL);
                 var query = a.prepareStatement(source("user", "PACKAGE BODY"))) {
                register(first);
                register(second);
                search(first, 4L, 3L, "найден");
                search(first, 2L, null, "нет");
                search(first, null, null, "нет");
                check(s.executeUpdate("delete from altora.stock where id=2") == 1);
                search(first, 4L, null, "пропуск");
                a.rollback();
                check(s.executeUpdate("insert into altora.stock values (2,1)") == 1);
                search(first, 4L, null, "дубль");
                a.rollback();
                search(first, 4L, 3L, "найден");
                search(second, 4L, 3L, "найден");
                query.setFetchSize(1);
                try (var rows = query.executeQuery()) {
                    read(rows, "PACKAGE BODY", BODY, writer);
                }
                try (var rows = query.executeQuery()) {
                    read(rows, "PACKAGE BODY", CHANGED, null);
                }
                stale(first);
                stale(second);
            }
            catalog(s, CHANGED, false);
            for (var session : new java.sql.Connection[]{a, b}) {
                try (var call = session.prepareCall(CALL)) {
                    register(call);
                    search(call, 4L, 1L, "найден");
                }
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-dictionary-");
        try {
            var db = root.resolve("db").toString();
            var create = new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl", "--package-dictionary");
            var open = new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl", "--package-dictionary");
            ServerTest.serve(create, PackageDictionaryServerTest::install);
            ServerTest.serve(open, PackageDictionaryServerTest::replace);
            ServerTest.serve(open, port -> {
                try (var a = connect(port, 12); var s = a.createStatement(); var call = a.prepareCall(CALL)) {
                    a.setAutoCommit(false);
                    catalog(s, CHANGED, false);
                    register(call);
                    search(call, 4L, 1L, "найден");
                }
            });
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, словарь, замена тела и восстановление обеих публикаций");
    }
}
