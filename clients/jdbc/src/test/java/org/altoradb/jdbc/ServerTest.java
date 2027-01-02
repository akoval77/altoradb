package org.altoradb.jdbc;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.math.BigInteger;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

import static org.altoradb.jdbc.V6Session.*;
import org.altoradb.jdbc.V6Session.Plan;

public final class ServerTest {
    private static final String SELECT = "select id, label, grp from app.t order by id";

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Неожиданный результат v6");
    }

    private static List<List<Object>> query(V6Session session, Plan plan) throws SQLException {
        Cursor cursor = (Cursor) session.execute(plan, List.of());
        var rows = session.fetch(cursor, 1);
        check(session.fetch(cursor, 1024).isEmpty());
        session.closeCursor(cursor);
        session.closeCursor(cursor);
        return rows;
    }

    private static void change(V6Session session, Plan plan, List<?> args) throws SQLException {
        Count count = (Count) session.execute(plan, args);
        check(BigInteger.ONE.equals(count.rows()));
    }

    // Держим блокировку в A, пока запрос B не получит адресный сигнал K.
    private static void cancelBlocked(V6Session b, Plan other) throws Exception {
        Plan plan = b.prepare("update app.t set grp = 9 where id = 1");
        FutureTask<Result> blocked = new FutureTask<>(() -> b.execute(plan, List.of()));
        new Thread(blocked).start();
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (true) {
            check(!b.cancel(other));
            if (b.cancel(plan)) break;
            check(!blocked.isDone() && System.nanoTime() < deadline);
            // Регистрация на сервере может запоздать относительно первого K.
            Thread.sleep(10);
        }
        try {
            blocked.get(5, TimeUnit.SECONDS);
            throw new AssertionError("Ожидалась отмена");
        } catch (java.util.concurrent.ExecutionException e) {
            check(e.getCause() instanceof ServerError error && error.code().equals("CANCELLED"));
        }
        check(!b.cancel(plan));
        b.release(plan);
    }

    private static void dollarInColumn(V6Session a, V6Session b) throws SQLException {
        a.ddl("create table app.t (id number primary key, a$b number)");
        Plan insert = a.prepare("insert into app.t values (:id, :v)");
        List<Long> row = List.of(1L, 42L);
        change(a, insert, row);
        Plan select = a.prepare("select * from app.t");
        check(select.columns().equals(List.of(new Column("ID", 0), new Column("A$B", 0))));
        check(query(a, select).equals(List.of(row)));
        a.transaction("commit");
        Plan other = b.prepare("select * from app.t");
        check(query(b, other).equals(List.of(row)));
        b.release(other);
        a.release(select);
        a.release(insert);
        a.ddl("drop table app.t");
    }

    private static void run(int port) throws Exception {
        try (V6Session a = new V6Session(port, 10000); V6Session b = new V6Session(port, 10000)) {
            check(a.sessionId() != b.sessionId());
            dollarInColumn(a, b);
            a.ddl("create table app.t (id number primary key, label varchar2(8), grp number not null)");
            Plan left = a.prepare(SELECT);
            Plan right = b.prepare(SELECT);
            check(left.kind() == Kind.SELECT && left.columns().equals(List.of(
                    new Column("ID", 0), new Column("LABEL", 8), new Column("GRP", 0))));
            Plan insert = a.prepare("insert into app.t values (:id, :label, :grp)");
            check(insert.kind() == Kind.INSERT && insert.columns().isEmpty());
            check(insert.parameters().equals(List.of("ID", "LABEL", "GRP")));
            List<Object> row = List.of(1L, "ёж", 7L);
            change(a, insert, row);
            check(query(a, left).equals(List.of(row)));
            check(query(b, right).isEmpty());
            a.transaction("commit");
            check(query(b, right).equals(List.of(row)));
            try {
                a.execute(insert, row);
                throw new AssertionError("Ожидался конфликт ключей");
            } catch (ServerError e) {
                check(e.code().equals("DUPLICATE_KEY"));
            }
            Plan update = a.prepare("update app.t set label = :v where grp = :g");
            check(update.kind() == Kind.UPDATE);
            change(a, update, List.of("", 7L));
            check(query(a, left).equals(List.of(Arrays.asList(1L, null, 7L))));
            check(query(b, right).equals(List.of(row)));
            cancelBlocked(b, right);
            a.transaction("rollback");
            check(query(a, left).equals(List.of(row)));
            check(query(b, right).equals(List.of(row)));
            a.release(update);
            a.release(insert);
            a.release(left);
            b.release(right);
            // Проверяем, что отказ от блоков не расходует лимит в 16 планов.
            for (int i = 0; i < 17; i++) {
                try {
                    a.prepare("begin sys.dbms_output.get_line(:s,:n); end;");
                    throw new AssertionError("Ожидался отказ от блока");
                } catch (SQLFeatureNotSupportedException expected) {
                    check(!a.isClosed());
                }
            }
            a.ddl("drop table app.t");
        }
    }

    @FunctionalInterface
    interface Scenario {
        void run(int port) throws Exception;
    }

    static void serve(ProcessBuilder command, Scenario scenario) throws Exception {
        Process server = command.start();
        try {
            var output = new BufferedReader(new InputStreamReader(server.getInputStream()));
            FutureTask<String> ready = new FutureTask<>(output::readLine);
            new Thread(ready).start();
            String line = ready.get(10, TimeUnit.SECONDS);
            check(line != null && line.matches("READY [0-9]{1,5}"));
            scenario.run(Integer.parseInt(line.substring(6)));
        } finally {
            server.destroyForcibly().waitFor();
        }
    }

    private static void serve(String executable, boolean typed) throws Exception {
        var command = new ProcessBuilder(executable, "--port", "0");
        if (typed) command.command().add("--typed-memory");
        serve(command, port -> {
            JoinServerTest.run(port, typed);
            if (typed) {
                V8ServerTest.run(port);
                V9ServerTest.run(port);
                V10ServerTest.run(port);
                V11ServerTest.run(port);
                SummaryServerTest.run(port);
                return;
            }
            V8ServerTest.reject(port, "8");
            V8ServerTest.reject(port, "9");
            V8ServerTest.reject(port, "10");
            V8ServerTest.reject(port, "11");
            run(port);
            MetadataTest.run(port);
            JdbcTest.run(port);
            V7ServerTest.run(port);
            SummaryServerTest.legacy(port);
        });
    }

    public static void main(String[] args) throws Exception {
        serve(args[0], false);
        System.out.println("OK altorad v6, две сессии, транзакции и отмена");
        serve(args[0], true);
        RequestJoinServerTest.run(args[0]);
        PackageServerTest.run(args[0]);
        InventoryServerTest.run(args[0]);
        StockReportServerTest.run(args[0]);
        StockStatusServerTest.run(args[0]);
        StockSearchServerTest.run(args[0]);
        PackageDictionaryServerTest.run(args[0]);
        StockCheckServerTest.run(args[0]);
        FulfillmentServerTest.run(args[0]);
        StockAuditServerTest.run(args[0]);
        DiscountServerTest.run(args[0]);
        StockCursorServerTest.run(args[0]);
        StockPickServerTest.run(args[0]);
        StockQuoteServerTest.run(args[0]);
        PickRequestServerTest.run(args[0]);
        PickRetryServerTest.run(args[0]);
        StockReserveServerTest.run(args[0]);
        StockReleaseServerTest.run(args[0]);
        WarehouseFunctionServerTest.run(args[0]);
    }
}
