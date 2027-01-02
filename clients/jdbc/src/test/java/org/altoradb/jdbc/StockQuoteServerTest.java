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

/** Расчёт свободного остатка в локальной записи %ROWTYPE и смена правила отбора. */
final class StockQuoteServerTest {
    private static final String SIGNATURE = "procedure check_pick(p_id in number, p_free out number, "
            + "p_need in number, p_status out varchar2(16))";
    private static final String SPEC = "create package altora.stock_quote as " + SIGNATURE + "; end;";
    private static final String BODY = """
            create or replace package body altora.stock_quote as
              @signature@ as
                v_bin altora.stock%ROWTYPE;
              begin
                p_free := null;
                if p_id is null or p_id <= 0 or p_need is null or p_need <= 0 then
                  p_status := 'ввод';
                else
                  select * into v_bin from altora.stock where id = p_id;
                  if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                     or v_bin.held < 0 or v_bin.held > v_bin.qty then
                    p_status := 'сверка';
                  else
                    v_bin.qty := v_bin.qty - v_bin.held;
                    p_free := v_bin.qty;
                    if v_bin.qty < p_need then
                      p_status := 'мало';
                    elsif v_bin.zone is null then
                      p_status := 'без зоны';
                    else
                      p_status := 'готово';
                    end if;
                  end if;
                end if;
              exception
                when no_data_found then p_status := 'пропуск';
                when too_many_rows then p_status := 'дубль';
              end check_pick;
            end stock_quote;
            """.replace("@signature@", SIGNATURE);
    private static final String BAD = BODY.replace("p_free := v_bin.qty;", "p_free := /* остаток */ v_bin.absent;");
    private static final String RESERVE = BODY.replace("v_bin.qty < p_need", "v_bin.qty <= p_need");
    private static final String CALL = "begin altora.stock_quote.check_pick(?, ?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Проверка свободного остатка через JDBC v12");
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
                row(rows, "ALTORA", "STOCK_QUOTE", part, Integer.toString(++line), "1", text);
            }
            check(!rows.next());
        }
    }

    private static void typo(Statement writer, Statement reader) throws SQLException {
        check(!writer.execute(BAD) && writer.getUpdateCount() == 0);
        var warning = writer.getWarnings();
        check(warning != null && "01000".equals(warning.getSQLState()) && warning.getNextWarning() == null);
        int offset = BAD.indexOf("absent");
        long line = BAD.substring(0, offset).lines().count();
        int column = BAD.codePointCount(BAD.lastIndexOf('\n', offset) + 1, offset) + 1;
        check(("PACKAGE BODY INVALID UNKNOWN_NAME (строка " + line + ", столбец " + column + ")")
                .equals(warning.getMessage()));
        try (var rows = reader.executeQuery("select * from user_errors")) {
            row(rows, "ALTORA", "STOCK_QUOTE", "PACKAGE BODY", Long.toString(line),
                    Integer.toString(column), "UNKNOWN_NAME");
            check(!rows.next());
        }
        source(reader, "PACKAGE BODY", BAD);
    }

    private static void catalog(Statement reader, String body) throws SQLException {
        source(reader, "PACKAGE", SPEC);
        source(reader, "PACKAGE BODY", body);
        try (var rows = reader.executeQuery("select * from user_errors")) {
            check(!rows.next());
        }
        try (var rows = reader.executeQuery("select * from user_arguments order by position")) {
            row(rows, "ALTORA", "STOCK_QUOTE", "CHECK_PICK", "P_ID", "1", "IN", "NUMBER", null);
            row(rows, "ALTORA", "STOCK_QUOTE", "CHECK_PICK", "P_FREE", "2", "OUT", "NUMBER", null);
            row(rows, "ALTORA", "STOCK_QUOTE", "CHECK_PICK", "P_NEED", "3", "IN", "NUMBER", null);
            row(rows, "ALTORA", "STOCK_QUOTE", "CHECK_PICK", "P_STATUS", "4", "OUT", "VARCHAR2", "16");
            check(!rows.next());
        }
    }

    private static void originalStock(Statement s) throws SQLException {
        try (var rows = s.executeQuery("select * from altora.stock where id < 6 order by id")) {
            row(rows, "1", "7", "2", "юг");
            row(rows, "2", "5", "5", "юг");
            row(rows, "3", null, "0", "юг");
            row(rows, "4", "7", "0", null);
            check(!rows.next());
        }
        // Для двух строк с одинаковым id порядок задаёт количество.
        try (var rows = s.executeQuery("select * from altora.stock where id >= 6 order by qty")) {
            row(rows, "6", "2", "0", "юг");
            row(rows, "6", "3", "0", "север");
            check(!rows.next());
        }
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(4, Types.VARCHAR);
    }

    private static void pick(CallableStatement p, Long id, Long need, Long expectedFree, String expectedStatus)
            throws SQLException {
        if (id == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, id);
        if (need == null) p.setNull(3, Types.NUMERIC);
        else p.setLong(3, need);
        check(!p.execute());
        long free = p.getLong(2);
        boolean freeNull = p.wasNull();
        String status = p.getString(4);
        boolean statusNull = p.wasNull();
        if (freeNull != (expectedFree == null) || free != (expectedFree == null ? 0L : expectedFree)
                || statusNull || !expectedStatus.equals(status)) {
            throw new AssertionError("Неверный OUT или wasNull при проверке свободного остатка");
        }
    }

    private static void cases(CallableStatement p, String exact) throws SQLException {
        pick(p, 1L, 5L, 5L, exact);
        pick(p, 1L, 4L, 5L, "готово");
        pick(p, 1L, 6L, 5L, "мало");
        pick(p, 2L, 1L, 0L, "мало");
        pick(p, 3L, 1L, null, "сверка");
        pick(p, 4L, 1L, 7L, "без зоны");
        pick(p, 4L, 8L, 7L, "мало");
        pick(p, 5L, 1L, null, "пропуск");
        pick(p, 6L, 1L, null, "дубль");
        pick(p, null, 1L, null, "ввод");
        pick(p, 0L, 1L, null, "ввод");
        pick(p, -1L, 1L, null, "ввод");
        pick(p, 1L, null, null, "ввод");
        pick(p, 1L, 0L, null, "ввод");
        pick(p, 1L, -1L, null, "ввод");
        pick(p, 5L, 0L, null, "ввод");
        pick(p, 6L, null, null, "ввод");
        pick(p, 1L, 5L, 5L, exact);
    }

    private static void invalidStock(Connection b, Statement s, CallableStatement p) throws SQLException {
        var before = b.setSavepoint("before_invalid_stock");
        for (String values : new String[]{"7,2,null,'юг'", "8,-1,0,'юг'", "9,2,-1,'юг'", "10,2,3,'юг'"}) {
            check(s.executeUpdate("insert into altora.stock values (" + values + ")") == 1);
        }
        for (long id = 7; id <= 10; id++) pick(p, id, 1L, null, "сверка");
        b.rollback(before);
    }

    private static void stale(CallableStatement p) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("Старый план пережил замену тела stock_quote");
        } catch (V6Session.ServerError e) {
            if (!"STALE_PACKAGE".equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 4}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("После STALE_PACKAGE доступен прежний OUT " + index);
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void install(Connection a, Connection b, Statement writer, Statement reader) throws SQLException {
        ddl(writer, "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))");
        for (String values : new String[]{"1,7,2,'юг'", "2,5,5,'юг'", "3,null,0,'юг'",
                "4,7,0,null", "6,2,0,'юг'", "6,3,0,'север'"}) {
            check(writer.executeUpdate("insert into altora.stock values (" + values + ")") == 1);
        }
        a.commit();
        ddl(writer, SPEC);
        typo(writer, reader);
        ddl(writer, BODY);
        catalog(reader, BODY);
        try (var p = b.prepareCall(CALL)) {
            register(p);
            invalidStock(b, reader, p);
            cases(p, "готово");
            originalStock(reader);
            originalStock(writer);
            ddl(writer, RESERVE);
            stale(p);
        }
    }

    private static void verify(int port, boolean create) throws SQLException {
        try (var a = connect(port, 12); var b = connect(port, 12);
             var writer = a.createStatement(); var reader = b.createStatement()) {
            a.setAutoCommit(false);
            b.setAutoCommit(false);
            if (create) install(a, b, writer, reader);
            catalog(reader, RESERVE);
            try (var fresh = b.prepareCall(CALL)) {
                register(fresh);
                cases(fresh, "мало");
            }
            originalStock(reader);
            originalStock(writer);
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-quote-");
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
        System.out.println("OK JDBC v12, свободный остаток по %ROWTYPE, смена правила и восстановление пакета");
    }
}
