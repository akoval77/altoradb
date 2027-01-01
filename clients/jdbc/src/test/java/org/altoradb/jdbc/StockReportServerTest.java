package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;
import java.util.Objects;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Сводка по диапазону, повтор после ошибки и открытие сохранённого пакета. */
final class StockReportServerTest {
    private static final String TOTALS = """
            procedure totals(p_last in number, p_total out number, p_empty in varchar2(16),
                             p_first out varchar2(16))""";
    private static final String BODY = """
            create or replace package body altora.stock_report as
              %s as
                v_qty number;
                v_label varchar2(16);
                v_total number := 0;
              begin
                p_first := p_empty;
                for i in reverse 1..p_last loop
                  select qty, label into v_qty, v_label from altora.stock where id = i;
                  if v_qty > 0 then
                    v_total := v_total + v_qty;
                    p_first := v_label;
                  end if;
                end loop;
                p_total := v_total;
              end;
            end;
            """.formatted(TOTALS);
    private static final String CALL = "begin altora.stock_report.totals(?, ?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неверная сводка остатков");
    }

    private static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(4, Types.VARCHAR);
    }

    private static void totals(CallableStatement p, long last, String empty, long sum, String first)
            throws SQLException {
        p.setLong(1, last);
        p.setString(3, empty);
        check(!p.execute());
        check(p.getLong(2) == sum && !p.wasNull());
        check(Objects.equals(p.getString(4), first) && p.wasNull() == (first == null));
    }

    private static void missingRow(CallableStatement p) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("Не обнаружен пропуск в диапазоне");
        } catch (V6Session.ServerError e) {
            if (!e.code().equals("NO_DATA_FOUND")) throw e;
        }
        for (int index : new int[]{2, 4}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("Доступен прежний OUT");
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void install(int port) throws SQLException {
        try (var c = connect(port, 12); var s = c.createStatement()) {
            c.setAutoCommit(false);
            s.execute("create table altora.stock(id number, qty number, label varchar2(16))");
            s.execute("create package altora.stock_report as " + TOTALS + "; end;");
            check(s.getWarnings() == null);
            s.execute(BODY.replace("v_total := v_total + v_qty", "i := 0"));
            var warning = s.getWarnings();
            check(warning != null && warning.getMessage().contains("WRITE_TO_INDEX"));
            s.execute(BODY);
            check(s.getWarnings() == null);
            check(s.executeUpdate("insert into altora.stock values (1,7,'чай')") == 1);
            check(s.executeUpdate("insert into altora.stock values (2,0,'кофе')") == 1);
            check(s.executeUpdate("insert into altora.stock values (3,null,'сок')") == 1);
            check(s.executeUpdate("insert into altora.stock values (4,5,'мёд')") == 1);
            c.commit();
            try (var p = c.prepareCall(CALL)) {
                register(p);
                totals(p, 3, "нет", 7, "чай");
                totals(p, 0, "нет", 0, "нет");
                totals(p, 0, "", 0, null);
                totals(p, 4, "нет", 12, "чай");
                var point = c.setSavepoint("S");
                check(s.executeUpdate("delete from altora.stock where id = 2") == 1);
                missingRow(p);
                c.rollback(point);
                totals(p, 4, "нет", 12, "чай");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-report-");
        try {
            String db = root.resolve("catalog").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), StockReportServerTest::install);
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> {
                try (var c = connect(port, 12); var p = c.prepareCall(CALL)) {
                    c.setAutoCommit(false);
                    register(p);
                    totals(p, 4, "нет", 12, "чай");
                }
            });
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, FOR с SELECT INTO, откат и перезапуск");
    }
}
