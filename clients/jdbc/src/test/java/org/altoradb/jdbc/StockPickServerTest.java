package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.sql.Statement;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Проверка зоны по %TYPE без записи в лист отбора. */
final class StockPickServerTest {
    private static final String SIGNATURE =
            "procedure preview(p_need in number, p_id out number, p_zone out varchar2(16))";
    private static final String SPEC = "create package altora.stock_pick as " + SIGNATURE + "; end;";
    private static final String BODY = """
            create or replace package body altora.stock_pick as
              @signature@ as
                v_id altora.pick_list.stock_id%TYPE;
                v_zone /* зона */ altora.pick_list.zone%TYPE;
              begin
                p_id := null;
                p_zone := null;
                if p_need > 0 then
                  for r in (select id, zone from altora.stock where qty >= p_need order by id asc) loop
                    v_id := r.id;
                    v_zone := r.zone;
                    if v_zone is null then
                      v_zone := 'вход';
                    end if;
                    p_id := v_id;
                    p_zone := v_zone;
                    exit when v_id is not null;
                  end loop;
                end if;
              end preview;
            end stock_pick;
            """.replace("@signature@", SIGNATURE);
    private static final String BAD = BODY.replace("pick_list.zone%TYPE", "pick_list.absent%TYPE");
    private static final String CALL = "begin altora.stock_pick.preview(?, ?, ?); end;";
    private static final String LIST =
            "create table altora.pick_list(stock_id number not null, zone varchar2(%s))";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Проверка листа отбора через JDBC v12");
    }

    private static void ddl(Statement s, String sql) throws SQLException {
        check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null);
    }

    private static void row(ResultSet rows, String... expected) throws SQLException {
        check(rows.next() && rows.getMetaData().getColumnCount() == expected.length);
        for (int i = 0; i < expected.length; i++) {
            String value = rows.getString(i + 1);
            check(rows.wasNull() == (expected[i] == null) && Objects.equals(value, expected[i]));
        }
    }

    private static void source(Statement s, String part, String sql) throws SQLException {
        try (var rows = s.executeQuery("select * from user_source where type='" + part + "' order by line")) {
            int line = 0;
            for (String text : sql.split("(?<=\n)")) {
                row(rows, "ALTORA", "STOCK_PICK", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next());
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0);
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()));
        int offset = BAD.indexOf("absent%TYPE");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()));
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "STOCK_PICK", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next());
        }
        source(reader, "PACKAGE BODY", BAD);
    }

    private static void catalog(Statement s) throws SQLException {
        source(s, "PACKAGE", SPEC);
        source(s, "PACKAGE BODY", BODY);
        try (var rows = s.executeQuery("select * from user_errors")) {
            check(!rows.next());
        }
        try (var rows = s.executeQuery("select * from user_arguments order by position")) {
            row(rows, "ALTORA", "STOCK_PICK", "PREVIEW", "P_NEED", "1", "IN", "NUMBER", null);
            row(rows, "ALTORA", "STOCK_PICK", "PREVIEW", "P_ID", "2", "OUT", "NUMBER", null);
            row(rows, "ALTORA", "STOCK_PICK", "PREVIEW", "P_ZONE", "3", "OUT", "VARCHAR2", "16");
            check(!rows.next());
        }
    }

    private static void emptyList(Statement s, int width) throws SQLException {
        try (var rows = s.executeQuery("select stock_id, zone from altora.pick_list")) {
            check(rows.getMetaData().getPrecision(2) == width);
            check(!rows.next());
        }
    }

    private static void preview(CallableStatement p, Long need, Long expectedId, String expectedZone)
            throws SQLException {
        if (need == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, need);
        check(!p.execute());
        long id = p.getLong(2);
        check(p.wasNull() == (expectedId == null) && id == (expectedId == null ? 0L : expectedId));
        String zone = p.getString(3);
        check(p.wasNull() == (expectedZone == null) && Objects.equals(zone, expectedZone));
    }

    private static void cases(CallableStatement p) throws SQLException {
        StockSearchServerTest.register(p);
        preview(p, 3L, 1L, "юг");
        preview(p, null, null, null);
        preview(p, 0L, null, null);
        preview(p, -1L, null, null);
        preview(p, 4L, 4L, "вход");
        preview(p, 13L, null, null);
        preview(p, 7L, 4L, "вход");
    }

    private static void install(Connection a, Connection b, Statement reader) throws SQLException {
        try (var writer = a.createStatement()) {
            ddl(writer, "create table altora.stock(id number primary key, qty number, zone varchar2(16))");
            ddl(writer, LIST.formatted(8));
            for (String values : new String[]{"4,7,null", "9,12,'север'", "1,3,'юг'", "2,null,'запад'"}) {
                check(writer.executeUpdate("insert into altora.stock values (" + values + ")") == 1);
            }
            a.commit();
            ddl(writer, SPEC);
            typo(writer, reader);
            ddl(writer, BODY);
            catalog(reader);
            try (var p = b.prepareCall(CALL)) {
                cases(p);
                p.setLong(1, 8L);
                StockSearchServerTest.failedCall(p, "STRING_LENGTH");
                preview(p, 4L, 4L, "вход");
                emptyList(reader, 8);
                ddl(writer, "drop table altora.pick_list");
                StockSearchServerTest.stale(p);
            }
            ddl(writer, LIST.formatted(12));
            try {
                b.prepareCall(CALL).close();
                throw new AssertionError("Ожидался INVALID_PACKAGE до перекомпиляции");
            } catch (V6Session.ServerError e) {
                if (!"INVALID_PACKAGE".equals(e.code())) throw e;
            }
            ddl(writer, "alter package altora.stock_pick compile body");
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12); var reader = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            if (create) install(a, b, reader);
            catalog(reader);
            try (var fresh = b.prepareCall(CALL)) {
                cases(fresh);
                preview(fresh, 8L, 9L, "север");
            }
            emptyList(reader, 12);
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-pick-");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl", "--package-dictionary"), port -> verify(port, true));
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl", "--package-dictionary"), port -> verify(port, false));
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, проверка зоны по %TYPE и восстановление пакета");
    }
}
