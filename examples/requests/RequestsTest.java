import java.io.ByteArrayOutputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.DriverManager;
import java.util.Comparator;
import java.util.Properties;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

/** Интеграционный тест на собственной дисковой базе. В отчёте только этапы. */
public final class RequestsTest {
    private static final String FIRST = "№1  120.24  2028-02-29T23:59:59\n";
    private static final String SECOND = "№2  120.25  2028-03-01T00:00:00\n";
    private static final String MANUAL = "№3  121.00  2028-02-29T12:00:00\n";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Неожиданный результат проверки журнала");
    }

    private static String run(String port, int status, String... command) {
        String[] args = new String[command.length + 1];
        args[0] = port;
        System.arraycopy(command, 0, args, 1, command.length);
        var stdout = new ByteArrayOutputStream();
        var stderr = new ByteArrayOutputStream();
        try (var out = new PrintStream(stdout, true, StandardCharsets.UTF_8);
             var err = new PrintStream(stderr, true, StandardCharsets.UTF_8)) {
            check(Requests.run(args, out, err) == status);
        }
        String error = stderr.toString(StandardCharsets.UTF_8);
        check(status == 0 ? error.isEmpty() : !error.isBlank()
                && !error.contains("Exception") && !error.contains("app.requests"));
        return stdout.toString(StandardCharsets.UTF_8);
    }

    private static void demo(String port, boolean repeat) {
        String output = run(port, 0);
        check(output.startsWith(repeat ? "ОК · повтор\n" : "ОК · изоляция\nОК · фиксация\n"));
        check(output.contains("ОК · сумма\n") && output.contains("ОК · срок\n"));
        check(output.endsWith("ОК · откат\n" + FIRST + SECOND));
        check(!output.contains(MANUAL));
    }

    private static void invalid(String port) {
        run("0", 2);
        run("65536", 2);
        run(port, 2, "list", "extra");
        run(port, 2, "summary", "2028-02-29T12:15");
        run(port, 2, "summary", "2028-02-29T12:15:00", "extra");
        run(port, 2, "above", "1".repeat(39));
        run(port, 2, "above", "1,23");
        run(port, 2, "due", "2028-02-29T23:59");
        run(port, 2, "due", "2028-02-29T23:59:59.01");
        for (String command : new String[] {"due", "summary"}) {
            String deadline = "2028-02-29T23:59:59";
            run(port, 2, command, "12.50");
            run(port, 2, command, "2028-02-29T23:59", "12.50");
            run(port, 2, command, deadline, "12,50");
            run(port, 2, command, deadline, "1e2");
            run(port, 2, command, deadline, "1".repeat(39));
            run(port, 2, command, deadline, "12.50", "extra");
        }
        run(port, 2, "add", "1", "10", "2028-02-29T00:00:00");
        run(port, 2, "add", "4", "10000000000", "2028-02-29T00:00:00");
        run(port, 2, "add", "4", "1.245", "2028-02-29T00:00:00");
        run(port, 2, "add", "4", "1.24", "2027-02-29T00:00:00");
    }

    private static void combined(String port) {
        String deadline = "2028-02-29T23:59:59";
        check(run(port, 0, "due", deadline, "120.24").equals(FIRST + MANUAL));
        check(run(port, 0, "summary", deadline, "120.24").equals("Заявок 2 · сумма 241.24\n"));
        // Первая заявка проходит только по сроку, вторая только по сумме.
        check(run(port, 0, "due", deadline, "120.241").equals(MANUAL));
        check(run(port, 0, "summary", deadline, "120.241").equals("Заявок 1 · сумма 121.00\n"));
        check(run(port, 0, "due", deadline, "121.001").equals("Заявок нет.\n"));
        check(run(port, 0, "summary", deadline, "121.001").equals("Заявок 0 · сумма —\n"));
    }

    private static void firstRun(String port) {
        invalid(port);
        check(run(port, 0, "summary").equals("Заявок 0 · сумма —\n"));
        demo(port, false);
        check(run(port, 0, "summary").equals("Заявок 2 · сумма 240.49\n"));
        check(run(port, 0, "summary", "2028-02-29T23:59:58").equals("Заявок 0 · сумма —\n"));
        check(run(port, 0, "summary", "2028-02-29T23:59:59").equals("Заявок 1 · сумма 120.24\n"));
        check(run(port, 0, "list").equals(FIRST + SECOND));
        check(run(port, 0, "above", "120.249").equals(SECOND));
        check(run(port, 0, "above", "120.25").equals("Заявок нет.\n"));
        check(run(port, 0, "due", "2028-02-29T23:59:59").equals(FIRST));
        check(run(port, 0, "due", "2028-03-01T00:00:00").equals(FIRST + SECOND));
        run(port, 0, "add", "3", "121", "2028-02-29T12:00:00");
        combined(port);
    }

    private static void reopen(String port) throws Exception {
        demo(port, true);
        combined(port);
        check(run(port, 0, "summary").equals("Заявок 3 · сумма 361.49\n"));
        check(run(port, 0, "summary", "2028-02-29T23:59:59").equals("Заявок 2 · сумма 241.24\n"));
        run(port, 1, "add", "3", "0.10", "2028-03-02T01:02:03");
        check(run(port, 0, "list").equals(FIRST + SECOND + MANUAL));
        check(run(port, 0, "above", "120.249").equals(SECOND + MANUAL));
        check(run(port, 0, "due", "2028-02-29T23:59:59").equals(FIRST + MANUAL));

        // Имитируем изменение одной демонстрационной записи извне.
        var options = new Properties();
        options.setProperty("protocolVersion", "11");
        try (var c = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
             var update = c.prepareStatement("update app.requests set amount = ? where id = ?")) {
            update.setBigDecimal(1, new java.math.BigDecimal("50.00"));
            update.setLong(2, 2);
            check(update.executeUpdate() == 1);
        }
        run(port, 1);
        check(run(port, 0, "list").equals(FIRST + "№2  50.00  2028-03-01T00:00:00\n" + MANUAL));

        // В базе с посторонней таблицей приложение не должно добавлять строки.
        try (var c = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
             var statement = c.createStatement()) {
            statement.execute("create table app.other(id number primary key)");
            run(port, 1, "add", "4", "10", "2028-03-02T01:02:03");
            try (var rows = statement.executeQuery("select id from app.requests order by id")) {
                for (long id = 1; id <= 3; id++) check(rows.next() && rows.getLong(1) == id);
                check(!rows.next());
            }
        }
    }

    private static void server(String executable, Path db, boolean reopen) throws Exception {
        var process = new ProcessBuilder(executable, "--port", "0", reopen ? "--open-typed" : "--create-typed",
                db.toString()).redirectError(ProcessBuilder.Redirect.DISCARD).start();
        try {
            var ready = new FutureTask<String>(process.inputReader()::readLine);
            new Thread(ready).start();
            String line = ready.get(10, TimeUnit.SECONDS);
            check(line != null && line.matches("READY [0-9]{1,5}"));
            String port = line.substring(6);
            if (reopen) reopen(port);
            else firstRun(port);
        } finally {
            process.destroyForcibly();
            check(process.waitFor(10, TimeUnit.SECONDS));
        }
    }

    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("requests-");
        try {
            Path db = dir.resolve("typed database");
            server(args[0], db, false);
            System.out.println("ОК · первый запуск и ручные команды");
            server(args[0], db, true);
            System.out.println("ОК · повторное открытие и сохранность записей");
        } finally {
            try (var files = Files.walk(dir)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
    }
}
