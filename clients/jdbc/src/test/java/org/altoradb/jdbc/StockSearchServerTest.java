package org.altoradb.jdbc;

import java.nio.file.Files;
import java.sql.CallableStatement;
import java.sql.SQLException;
import java.sql.Types;
import java.util.Comparator;

import static org.altoradb.jdbc.V7PeerTest.connect;

/** Поиск до первого положительного остатка, смена тела и восстановление пакета. */
final class StockSearchServerTest {
    private static final String PROCEDURE = """
            procedure first_available(p_last in number, p_id out number, p_status out varchar2(16))""";
    static final String BODY = """
            create or replace package body altora.stock_search as
              %s as
                v_id number := 1;
                v_qty number;
              begin
                p_id := null;
                p_status := 'нет';
                while v_id <= p_last loop
                  select qty into v_qty from altora.stock where id = v_id;
                  if v_qty > 0 then
                    p_id := v_id;
                    p_status := 'найден';
                  end if;
                  exit when v_qty > 0;
                  v_id := v_id + 1;
                end loop;
              exception
                when no_data_found then
                  p_status := 'пропуск';
                when too_many_rows then
                  p_status := 'дубль';
              end;
            end;
            """.formatted(PROCEDURE);
    static final String SPEC = "create package altora.stock_search as " + PROCEDURE + "; end;";
    static final String CALL = "begin altora.stock_search.first_available(?, ?, ?); end;";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Поиск первого доступного товара");
    }

    static void register(CallableStatement p) throws SQLException {
        p.registerOutParameter(2, Types.NUMERIC);
        p.registerOutParameter(3, Types.VARCHAR);
    }

    static void search(CallableStatement p, Long last, Long expectedId, String status)
            throws SQLException {
        if (last == null) p.setNull(1, Types.NUMERIC);
        else p.setLong(1, last);
        check(!p.execute());
        long id = p.getLong(2);
        boolean missing = p.wasNull();
        check(missing == (expectedId == null));
        check(id == (missing ? 0L : expectedId));
        check(status.equals(p.getString(3)) && !p.wasNull());
    }

    static void stale(CallableStatement p) throws SQLException {
        failedCall(p, "STALE_PACKAGE");
    }

    static void failedCall(CallableStatement p, String code) throws SQLException {
        try {
            p.execute();
            throw new AssertionError("Ожидался " + code);
        } catch (V6Session.ServerError e) {
            if (!code.equals(e.code())) throw e;
        }
        for (int index : new int[]{2, 3}) {
            try {
                if (index == 2) p.getLong(index);
                else p.getString(index);
                throw new AssertionError("Прежний OUT доступен после ошибки");
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }
    }

    private static void install(int port) throws SQLException {
        try (var c = connect(port, 12); var s = c.createStatement()) {
            c.setAutoCommit(false);
            s.execute("create table altora.stock (id number, qty number)");
            s.execute(SPEC);
            check(s.getWarnings() == null);
            s.execute(BODY);
            check(s.getWarnings() == null);
            check(s.executeUpdate("insert into altora.stock values (1, 0)") == 1);
            check(s.executeUpdate("insert into altora.stock values (2, null)") == 1);
            check(s.executeUpdate("insert into altora.stock values (3, 7)") == 1);
            check(s.executeUpdate("insert into altora.stock values (4, 1)") == 1);
            check(s.executeUpdate("insert into altora.stock values (4, 2)") == 1);
            c.commit();

            try (var p = c.prepareCall(CALL)) {
                register(p);
                search(p, 4L, 3L, "найден");
                search(p, 2L, null, "нет");
                search(p, 3L, 3L, "найден");
                search(p, 0L, null, "нет");
                search(p, null, null, "нет");

                var beforeDelete = c.setSavepoint("D");
                check(s.executeUpdate("delete from altora.stock where id = 2") == 1);
                search(p, 4L, null, "пропуск");
                c.rollback(beforeDelete);
                search(p, 4L, 3L, "найден");

                var beforeInsert = c.setSavepoint("I");
                check(s.executeUpdate("insert into altora.stock values (2, 1)") == 1);
                search(p, 4L, null, "дубль");
                c.rollback(beforeInsert);
                search(p, 4L, 3L, "найден");

                var beforeUpdate = c.setSavepoint("U");
                check(s.executeUpdate("update altora.stock set qty = 0 where id = 3") == 1);
                search(p, 3L, null, "нет");
                search(p, 4L, null, "дубль");
                c.rollback(beforeUpdate);
                search(p, 4L, 3L, "найден");

                s.execute(BODY.replace("v_id <= p_last", "p_last >= v_id"));
                check(s.getWarnings() == null);
                stale(p);
            }
            try (var fresh = c.prepareCall(CALL)) {
                register(fresh);
                search(fresh, 4L, 3L, "найден");
            }
        }
    }

    static void run(String executable) throws Exception {
        var root = Files.createTempDirectory("altora-stock-search");
        try {
            String db = root.resolve("db").toString();
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl"), StockSearchServerTest::install);
            ServerTest.serve(new ProcessBuilder(executable, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl"), port -> {
                try (var c = connect(port, 12); var p = c.prepareCall(CALL)) {
                    c.setAutoCommit(false);
                    register(p);
                    search(p, 4L, 3L, "найден");
                }
            });
        } finally {
            try (var files = Files.walk(root)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
        System.out.println("OK JDBC v12, поиск по остаткам и восстановление пакета");
    }
}
