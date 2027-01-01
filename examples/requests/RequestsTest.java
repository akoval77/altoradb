import java.io.ByteArrayOutputStream;
import java.io.PrintStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.Comparator;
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

    private static void rejectReport(Connection c) throws SQLException {
        try {
            Requests.requireStatuses(c);
            throw new AssertionError("Принята база без схемы отчёта");
        } catch (SQLException expected) {
            // Отказ до выполнения команды.
        }
    }

    private static void firstRun(String port) throws SQLException {
        invalid(port);
        try (var c = Requests.connect(Integer.parseInt(port))) {
            rejectReport(c);
            check(Requests.schema(c) == Requests.Schema.EMPTY);
        }
        check(run(port, 0, "summary").equals("Заявок 0 · сумма —\n"));
        try (var c = Requests.connect(Integer.parseInt(port))) {
            rejectReport(c);
            check(Requests.schema(c) == Requests.Schema.REQUESTS);
            check(run(port, 0, "list").equals("Заявок нет.\n"));
        }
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
        try (var c = Requests.connect(Integer.parseInt(port));
             var update = c.prepareStatement("update app.requests set amount = ? where id = ?")) {
            update.setBigDecimal(1, new java.math.BigDecimal("50.00"));
            update.setLong(2, 2);
            check(update.executeUpdate() == 1);
        }
        run(port, 1);
        check(run(port, 0, "list").equals(FIRST + "№2  50.00  2028-03-01T00:00:00\n" + MANUAL));

        // В базе с посторонней таблицей приложение не должно добавлять строки.
        try (var c = Requests.connect(Integer.parseInt(port));
             var statement = c.createStatement()) {
            statement.execute("create table app.other(id number primary key)");
            run(port, 1, "add", "4", "10", "2028-03-02T01:02:03");
            try (var rows = statement.executeQuery("select id from app.requests order by id")) {
                for (long id = 1; id <= 3; id++) check(rows.next() && rows.getLong(1) == id);
                check(!rows.next());
            }
        }
    }

    private static void extended(String port) throws SQLException {
        try (var c = Requests.connect(Integer.parseInt(port)); var statement = c.createStatement()) {
            // Обратный порядок создания. Одна STATUSES не является пустой базой.
            statement.execute("create table app.statuses (request_id number primary key, status varchar2(12) not null)");
            check(run(port, 1, "list").isEmpty());
            Requests.createRequests(c);
            Requests.requireStatuses(c);
            check(run(port, 0, "list").equals("Заявок нет.\n"));
            statement.execute("create table app.extra (id number)");
            rejectReport(c);
            rejectAdd(port, c);
        }
    }

    private static void rejectAdd(String port, Connection c) throws SQLException {
        check(run(port, 1, "add", "3", "10", "2028-03-02T01:02:03").isEmpty());
        try (var statement = c.createStatement(); var rows = statement.executeQuery("select id from app.requests")) {
            check(!rows.next());
        }
    }

    private static void invalidStatuses(String port, String definition) throws SQLException {
        try (var c = Requests.connect(Integer.parseInt(port)); var statement = c.createStatement()) {
            Requests.createRequests(c);
            statement.execute("create table app.statuses (" + definition + ")");
            rejectReport(c);
            rejectAdd(port, c);
        }
    }

    @FunctionalInterface
    private interface Scenario {
        void run(String port) throws Exception;
    }

    private static void server(String executable, Path db, boolean reopen, Scenario scenario) throws Exception {
        var process = new ProcessBuilder(executable, "--port", "0", reopen ? "--open-typed" : "--create-typed",
                db.toString()).redirectError(ProcessBuilder.Redirect.DISCARD).start();
        try {
            var ready = new FutureTask<String>(process.inputReader()::readLine);
            new Thread(ready).start();
            String line = ready.get(10, TimeUnit.SECONDS);
            check(line != null && line.matches("READY [0-9]{1,5}"));
            String port = line.substring(6);
            scenario.run(port);
        } finally {
            process.destroyForcibly();
            check(process.waitFor(10, TimeUnit.SECONDS));
        }
    }

    private static void initialize(String binary, Path dir) throws Exception {
        server(binary, dir.resolve("source"), false, source -> {
            server(binary, dir.resolve("snapshot"), false, target -> {
                run(target, 2, "init-statuses", "65536");
                run(target, 2, "init-statuses", source, "extra");
                run(target, 1, "init-statuses", source); // нет таблицы в источнике
                try (var c = Requests.connect(Integer.parseInt(source));
                     var other = Requests.connect(Integer.parseInt(target))) {
                    check(Requests.schema(c) == Requests.Schema.EMPTY && Requests.schema(other) == Requests.Schema.EMPTY);
                }
                run(source, 0);
                run(source, 0, "add", "3", "121.00", "2028-02-29T12:00:00");
                run(target, 0, "init-statuses", source);
                run(target, 1, "init-statuses");
                run(source, 1, "init-statuses");
                check(run(source, 0, "list").equals(FIRST + SECOND + MANUAL));
                run(source, 0, "add", "4", "0.01", "2028-02-29T12:00:00");
                check(run(target, 0, "list").equals(FIRST + SECOND + MANUAL));
            });
        });
        server(binary, dir.resolve("snapshot"), true, target -> {
            check(run(target, 0, "list").equals(FIRST + SECOND + MANUAL));
            try (var c = Requests.connect(Integer.parseInt(target))) {
                Requests.requireStatuses(c);
            }
        });
        server(binary, dir.resolve("empty"), false, source -> {
            check(run(source, 0, "list").equals("Заявок нет.\n"));
            server(binary, dir.resolve("no rows"), false, target -> {
                run(target, 0, "init-statuses", source);
                check(run(target, 0, "list").equals("Заявок нет.\n"));
            });
        });
        server(binary, dir.resolve("pair"), false, target -> {
            try (var listener = new java.net.ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"))) {
                var disconnect = new FutureTask<>(() -> {
                    listener.accept().close();
                    return true;
                });
                new Thread(disconnect).start();
                run(target, 1, "init-statuses", Integer.toString(listener.getLocalPort()));
                check(disconnect.get(10, TimeUnit.SECONDS));
            }
            run(target, 0, "init-statuses");
            check(run(target, 0, "list").equals(FIRST + SECOND));
        });
    }

    private static void status(java.sql.Connection c, String expected) throws Exception {
        try (var statement = c.createStatement();
             var rows = statement.executeQuery("select request_id, status from app.statuses")) {
            if (expected != null) check(rows.next() && rows.getLong(1) == 1 && expected.equals(rows.getString(2)));
            check(!rows.next());
        }
    }

    private static void changes(String binary, Path dir) throws Exception {
        server(binary, dir.resolve("empty for status"), false, port -> {
            run(port, 1, "set-status", "1", "NEW");
            try (var reader = Requests.connect(Integer.parseInt(port))) {
                check(Requests.schema(reader) == Requests.Schema.EMPTY);
            }
        });
        server(binary, dir.resolve("source"), true, port -> run(port, 1, "set-status", "1", "NEW"));
        server(binary, dir.resolve("pair"), true, port -> {
            run(port, 2, "set-status", "1", "INVALID");
            run(port, 2, "set-status", "0", "NEW");
            run(port, 1, "set-status", "3", "NEW");
            try (var writer = Requests.connect(Integer.parseInt(port));
                 var reader = Requests.connect(Integer.parseInt(port))) {
                writer.setAutoCommit(false);
                Requests.setStatus(writer, 1, "NEW");
                status(reader, null);
                status(writer, "NEW");
                writer.rollback();
                status(writer, null);
                run(port, 0, "set-status", "1", "WAIT");
                run(port, 0, "set-status", "1", "WAIT");
                status(reader, "WAIT");
                Requests.setStatus(writer, 1, "DONE");
                status(reader, "WAIT");
                status(writer, "DONE");
                writer.rollback();
                status(writer, "WAIT");
                Requests.setStatus(writer, 1, "DONE");
                writer.commit();
                status(reader, "DONE");
            }
            run(port, 0, "set-status", "2", "NEW");
            run(port, 0, "add", "3", "121.00", "2028-02-29T12:00:00");
            run(port, 0, "set-status", "3", "DONE");
            check(run(port, 0, "list").equals(FIRST + SECOND + MANUAL));
            check(run(port, 0, "due", "2028-02-29T23:59:59").equals(FIRST + MANUAL));
            check(run(port, 0, "summary").equals("Заявок 3 · сумма 361.49\n"));
        });
    }

    private static void reports(String binary, Path dir) throws Exception {
        String deadline = "2028-03-01T00:00:00";
        String empty = "Подходящих групп нет.\n";
        server(binary, dir.resolve("source"), true, port -> run(port, 1, "statuses", deadline));
        server(binary, dir.resolve("no rows"), true, port ->
                check(run(port, 0, "statuses", deadline, "1").equals(empty)));
        server(binary, dir.resolve("pair"), true, port -> {
            for (String n : new String[]{"0", "-1", "1.5", "+2", "2e0", "1 ", "9223372036854775808"}) {
                run(port, 2, "statuses", deadline, n);
            }
            run(port, 2, "statuses", "2028-03-01T00:00");
            run(port, 2, "statuses", deadline, "1", "extra");
            check(run(port, 0, "statuses", deadline, Long.toString(Long.MAX_VALUE)).equals(empty));
            String done = "DONE · заявок 2 · сумма 241.24\n";
            check(run(port, 0, "statuses", deadline).equals(done));
            String all = done + "NEW · заявок 1 · сумма 120.25\n";
            check(run(port, 0, "statuses", deadline, "1").equals(all));
            run(port, 0, "add", "4", "0.00", deadline);
            check(run(port, 0, "statuses", deadline, "1").equals(all + "Без статуса · заявок 1 · сумма 0.00\n"));
            check(run(port, 0, "statuses", "2028-02-29T23:59:59", "1").equals(done));
        });
    }

    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("requests-");
        try {
            initialize(args[0], dir);
            System.out.println("ОК · создание журнала и импорт снимка");
            changes(args[0], dir);
            System.out.println("ОК · видимость статусов, фиксация и откат");
            reports(args[0], dir);
            System.out.println("ОК · отбор и порядок статусов");
            Path db = dir.resolve("typed database");
            server(args[0], db, false, RequestsTest::firstRun);
            System.out.println("ОК · первый запуск и ручные команды");
            server(args[0], db, true, RequestsTest::reopen);
            System.out.println("ОК · повторное открытие и сохранность записей");
            server(args[0], dir.resolve("extended"), false, RequestsTest::extended);
            server(args[0], dir.resolve("width"), false, port ->
                    invalidStatuses(port, "request_id number primary key, status varchar2(11) not null"));
            server(args[0], dir.resolve("key"), false, port ->
                    invalidStatuses(port, "request_id number not null, status varchar2(12) not null"));
            System.out.println("ОК · проверка схемы без записи");
        } finally {
            try (var files = Files.walk(dir)) {
                for (var path : files.sorted(Comparator.reverseOrder()).toList()) Files.delete(path);
            }
        }
    }
}
