import java.io.PrintStream;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.DriverManager;
import java.sql.PreparedStatement;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.time.DateTimeException;
import java.time.LocalDateTime;
import java.time.format.DateTimeFormatter;
import java.time.format.ResolverStyle;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Objects;
import java.util.Properties;

/** Журнал синтетических заявок. Нужна отдельная типизированная база AltoraDB. */
public final class Requests {
    private static final DateTimeFormatter TIME = DateTimeFormatter.ofPattern("uuuu-MM-dd'T'HH:mm:ss")
            .withResolverStyle(ResolverStyle.STRICT);
    private record Request(long id, BigDecimal amount, LocalDateTime due) {}

    private static final Request FIRST = new Request(1, new BigDecimal("120.24"),
            LocalDateTime.of(2028, 2, 29, 23, 59, 59));
    private static final Request SECOND = new Request(2, new BigDecimal("120.25"), FIRST.due.plusSeconds(1));
    private static final List<Request> PAIR = List.of(FIRST, SECOND);

    static Connection connect(int port) throws SQLException {
        var options = new Properties();
        options.setProperty("protocolVersion", "11");
        options.setProperty("protocolExtensions", "1536");
        return DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port, options);
    }

    private static void check(boolean ok) throws SQLException {
        if (!ok) throw new SQLException();
    }

    private static void column(ResultSet columns, String name, String type, int size, Integer scale)
            throws SQLException {
        check(columns.next() && name.equals(columns.getString("COLUMN_NAME"))
                && type.equals(columns.getString("TYPE_NAME"))
                && size == columns.getInt("COLUMN_SIZE")
                && Objects.equals(scale, columns.getObject("DECIMAL_DIGITS", Integer.class))
                && columns.getInt("NULLABLE") == DatabaseMetaData.columnNoNulls);
    }

    enum Schema { EMPTY, REQUESTS, STATUSES }

    // Для источника и отчёта проверка каталога не должна создавать таблицы.
    static Schema schema(Connection c) throws SQLException {
        var md = c.getMetaData();
        var names = new HashSet<String>();
        try (var tables = md.getTables(null, null, "%", null)) {
            while (tables.next()) {
                check("APP".equals(tables.getString("TABLE_SCHEM"))
                        && names.add(tables.getString("TABLE_NAME")));
            }
        }
        if (names.isEmpty()) return Schema.EMPTY;
        check(names.remove("REQUESTS"));
        boolean statuses = names.remove("STATUSES");
        check(names.isEmpty());

        try (var columns = md.getColumns(null, "APP", "REQUESTS", "%");
             var keys = md.getPrimaryKeys(null, "APP", "REQUESTS")) {
            column(columns, "ID", "NUMBER", 19, 0);
            column(columns, "AMOUNT", "NUMBER", 12, 2);
            column(columns, "DUE", "DATE", 19, 0);
            check(!columns.next() && keys.next() && "ID".equals(keys.getString("COLUMN_NAME")) && !keys.next());
        }
        if (!statuses) return Schema.REQUESTS;
        try (var columns = md.getColumns(null, "APP", "STATUSES", "%");
             var keys = md.getPrimaryKeys(null, "APP", "STATUSES")) {
            column(columns, "REQUEST_ID", "NUMBER", 19, 0);
            column(columns, "STATUS", "VARCHAR2", 12, null);
            check(!columns.next() && keys.next() && "REQUEST_ID".equals(keys.getString("COLUMN_NAME"))
                    && !keys.next());
        }
        return Schema.STATUSES;
    }

    static void requireStatuses(Connection c) throws SQLException {
        check(schema(c) == Schema.STATUSES);
    }

    static void createRequests(Connection c) throws SQLException {
        try (var statement = c.createStatement()) {
            statement.execute("create table app.requests(id number primary key, "
                    + "amount number(12,2) not null, due date not null)");
        }
    }

    private static void openJournal(Connection c) throws SQLException {
        if (schema(c) == Schema.EMPTY) createRequests(c);
    }

    private static void insert(Connection c, Request request) throws SQLException {
        try (var add = c.prepareStatement("insert into app.requests values (?, ?, ?)")) {
            add.setLong(1, request.id);
            add.setBigDecimal(2, request.amount);
            add.setObject(3, request.due);
            check(add.executeUpdate() == 1);
        }
    }

    // У списка и сводки одинаковые условия и порядок параметров.
    private record Filter(String clause, Object... parameters) {
        void bind(PreparedStatement query) throws SQLException {
            for (int i = 0; i < parameters.length; i++) {
                if (parameters[i] instanceof BigDecimal amount) query.setBigDecimal(i + 1, amount);
                else query.setObject(i + 1, parameters[i]);
            }
        }
    }

    private static Filter due(LocalDateTime deadline, BigDecimal minimum) {
        if (minimum == null) return new Filter(" where due <= ?", deadline);
        return new Filter(" where due <= ? and amount >= ?", deadline, minimum);
    }

    private static List<Request> read(Connection c, Filter filter) throws SQLException {
        var result = new ArrayList<Request>();
        String sql = "select id, amount, due from app.requests" + filter.clause + " order by id";
        try (var query = c.prepareStatement(sql)) {
            filter.bind(query);
            try (var rows = query.executeQuery()) {
                while (rows.next()) {
                    result.add(new Request(rows.getLong(1), rows.getBigDecimal(2),
                            rows.getObject(3, LocalDateTime.class)));
                }
            }
        }
        return result;
    }

    // Читаем один снимок и закрываем источник до первого изменения цели.
    private static List<Request> snapshot(int port) throws SQLException {
        try (var source = connect(port)) {
            check(schema(source) == Schema.REQUESTS);
            return read(source, new Filter(""));
        }
    }

    private static void initialize(Connection target, Integer sourcePort, PrintStream out) throws SQLException {
        check(schema(target) == Schema.EMPTY);
        var entries = sourcePort == null ? PAIR : snapshot(sourcePort);
        // DDL фиксируется отдельно. Все заявки записываем одной транзакцией после DDL.
        createRequests(target);
        try (var statement = target.createStatement()) {
            statement.execute("create table app.statuses(request_id number primary key, "
                    + "status varchar2(12) not null)");
        }
        for (var request : entries) insert(target, request);
        target.commit();
        out.println("Журнал статусов создан. Заявок " + entries.size() + ".");
    }

    // Границу транзакции задаёт вызывающая сторона. PK защищает от двух
    // одновременных вставок статуса для одной заявки.
    static void setStatus(Connection c, long id, String status) throws SQLException {
        try (var find = c.prepareStatement("select id from app.requests where id = ?")) {
            find.setLong(1, id);
            try (var rows = find.executeQuery()) {
                check(rows.next() && rows.getLong(1) == id && !rows.next());
            }
        }
        try (var update = c.prepareStatement("update app.statuses set status = ? where request_id = ?")) {
            update.setString(1, status);
            update.setLong(2, id);
            int changed = update.executeUpdate();
            if (changed == 1) return;
            check(changed == 0);
        }
        try (var add = c.prepareStatement("insert into app.statuses values (?, ?)")) {
            add.setLong(1, id);
            add.setString(2, status);
            check(add.executeUpdate() == 1);
        }
    }

    private static List<Request> samples(Connection c) throws SQLException {
        return read(c, new Filter(" where id <= ?", SECOND.id));
    }

    private static List<Request> above(Connection c, BigDecimal threshold) throws SQLException {
        return read(c, new Filter(" where amount > ?", threshold));
    }

    private static void summary(Connection c, PrintStream out, Filter filter) throws SQLException {
        String sql = "select count(*) as n, sum(amount) as total from app.requests";
        try (var query = c.prepareStatement(sql + filter.clause)) {
            filter.bind(query);
            try (var rows = query.executeQuery()) {
                check(rows.next());
                long count = rows.getLong(1);
                check(!rows.wasNull() && count >= 0);
                var amount = rows.getBigDecimal(2);
                // В этом журнале сумма отдельной заявки обязательна.
                check(rows.wasNull() == (count == 0) && !rows.next());
                out.println("Заявок " + count + " · сумма " + (amount == null ? "—" : amount.toPlainString()));
            }
        }
    }

    private static void statuses(Connection c, PrintStream out, LocalDateTime deadline, long minimum)
            throws SQLException {
        // HAVING принимает литерал. В запрос попадает только запись проверенного числа.
        String sql = "select statuses.status, count(*) as hits, sum(requests.amount) as total"
                + " from app.requests left join app.statuses on requests.id = statuses.request_id"
                + " where requests.due <= ? group by statuses.status"
                + " having count(*) >= " + Long.toString(minimum)
                + " order by count(*) desc, statuses.status asc";
        try (var query = c.prepareStatement(sql)) {
            query.setObject(1, deadline);
            try (var rows = query.executeQuery()) {
                boolean found = false;
                while (rows.next()) {
                    String status = rows.getString(1);
                    if (rows.wasNull()) status = "Без статуса";
                    long count = rows.getLong(2);
                    check(!rows.wasNull() && count >= minimum);
                    var total = rows.getBigDecimal(3);
                    check(!rows.wasNull() && total.scale() == 2);
                    out.println(status + " · заявок " + count + " · сумма " + total.toPlainString());
                    found = true;
                }
                if (!found) out.println("Подходящих групп нет.");
            }
        }
    }

    private static long minimumCount(String value) {
        if (!value.matches("[0-9]+")) throw new IllegalArgumentException();
        long minimum = Long.parseLong(value);
        if (minimum < 1) throw new IllegalArgumentException();
        return minimum;
    }

    private static void show(PrintStream out, List<Request> rows) {
        if (rows.isEmpty()) out.println("Заявок нет.");
        for (var row : rows) {
            out.println("№" + row.id + "  " + row.amount.toPlainString() + "  " + TIME.format(row.due));
        }
    }

    private static void demo(Connection writer, Connection reader, PrintStream out) throws SQLException {
        var initial = samples(reader);
        if (initial.isEmpty()) {
            insert(writer, FIRST);
            insert(writer, SECOND);
            check(samples(writer).equals(PAIR) && samples(reader).isEmpty());
            out.println("ОК · изоляция");
            writer.commit();
            check(samples(reader).equals(PAIR));
            out.println("ОК · фиксация");
        } else {
            check(initial.equals(PAIR));
            out.println("ОК · повтор");
        }
        show(out, samples(reader));

        // Исключаем из сверки ручные заявки, которые тоже могут пройти фильтр.
        var threshold = new BigDecimal("120.249");
        var higher = above(reader, threshold).stream().filter(r -> r.id <= SECOND.id).toList();
        check(higher.equals(List.of(SECOND)));
        out.println("ОК · сумма");
        out.println("Сумма больше " + threshold.toPlainString());
        show(out, higher);

        var earlier = read(reader, due(FIRST.due, null)).stream().filter(r -> r.id <= SECOND.id).toList();
        check(earlier.equals(List.of(FIRST)));
        out.println("ОК · срок");
        out.println("Срок до " + TIME.format(FIRST.due) + " включительно");
        show(out, earlier);

        var changed = new Request(FIRST.id, new BigDecimal("130.00"), FIRST.due);
        try (var update = writer.prepareStatement("update app.requests set amount = ? where id = ?")) {
            update.setBigDecimal(1, changed.amount);
            update.setLong(2, changed.id);
            check(update.executeUpdate() == 1);
            var current = samples(writer);
            check(current.equals(List.of(changed, SECOND)) && samples(reader).equals(PAIR));
            out.println("Изменение в первом подключении");
            show(out, current);
        } finally {
            writer.rollback();
        }
        var restored = samples(writer);
        check(restored.equals(PAIR) && samples(reader).equals(PAIR));
        out.println("ОК · откат");
        show(out, restored);
    }

    private static LocalDateTime time(String value) {
        var date = LocalDateTime.parse(value, TIME);
        if (value.length() != 19 || date.getYear() < 1) throw new IllegalArgumentException();
        return date;
    }

    private static BigDecimal parseThreshold(String value) {
        if (!value.matches("-?[0-9]+(\\.[0-9]+)?")) throw new IllegalArgumentException();
        var amount = new BigDecimal(value);
        if (amount.precision() > 38) throw new IllegalArgumentException();
        return amount;
    }

    @FunctionalInterface
    private interface Command {
        void execute(Connection c, PrintStream out) throws SQLException;
    }

    private static Command parse(int port, String[] args) {
        if (port < 1 || port > 65535) throw new IllegalArgumentException();
        if (args.length == 1) return (writer, out) -> {
            try (var reader = connect(port)) {
                demo(writer, reader, out);
            }
        };
        if (args[1].equals("init-statuses")) {
            if (args.length == 2) return (c, out) -> initialize(c, null, out);
            if (args.length != 3 || !args[2].matches("[0-9]{1,5}")) throw new IllegalArgumentException();
            int source = Integer.parseInt(args[2]);
            if (source < 1 || source > 65535 || source == port) throw new IllegalArgumentException();
            return (c, out) -> initialize(c, source, out);
        }
        if (args.length == 4 && args[1].equals("set-status") && args[2].matches("[0-9]+")
                && args[3].matches("NEW|WAIT|DONE")) {
            long id = Long.parseLong(args[2]);
            if (id < 1) throw new IllegalArgumentException();
            return (c, out) -> {
                setStatus(c, id, args[3]);
                c.commit();
                out.println("Статус сохранён.");
            };
        }
        if ((args.length == 3 || args.length == 4) && args[1].equals("statuses")) {
            var deadline = time(args[2]);
            long minimum = args.length == 4 ? minimumCount(args[3]) : 2;
            return (c, out) -> statuses(c, out, deadline, minimum);
        }
        if (args.length == 2 && args[1].equals("summary")) {
            return (c, out) -> summary(c, out, new Filter(""));
        }
        if (args.length == 2 && args[1].equals("list")) {
            return (c, out) -> show(out, read(c, new Filter("")));
        }
        if (args.length == 3 && args[1].equals("above")) {
            var threshold = parseThreshold(args[2]);
            return (c, out) -> show(out, above(c, threshold));
        }
        if ((args.length == 3 || args.length == 4) && (args[1].equals("due") || args[1].equals("summary"))) {
            var filter = due(time(args[2]), args.length == 4 ? parseThreshold(args[3]) : null);
            if (args[1].equals("summary")) return (c, out) -> summary(c, out, filter);
            return (c, out) -> show(out, read(c, filter));
        }
        if (args.length == 5 && args[1].equals("add") && args[2].matches("[0-9]+")
                && args[3].matches("[0-9]{1,10}(\\.[0-9]{1,2})?")) {
            var request = new Request(Long.parseLong(args[2]), new BigDecimal(args[3]), time(args[4]));
            if (request.id <= SECOND.id) throw new IllegalArgumentException();
            return (c, out) -> {
                insert(c, request);
                c.commit();
                out.println("Заявка добавлена.");
            };
        }
        throw new IllegalArgumentException();
    }

    static int run(String[] args, PrintStream out, PrintStream err) {
        int port;
        Command command;
        try {
            if (args.length == 0 || !args[0].matches("[0-9]{1,5}")) throw new IllegalArgumentException();
            port = Integer.parseInt(args[0]);
            command = parse(port, args);
        } catch (IllegalArgumentException | DateTimeException invalid) {
            err.println("Проверьте порт, команду и параметры.");
            err.println("Requests ПОРТ [list | add НОМЕР СУММА СРОК | above ПОРОГ | due СРОК [МИНИМУМ] | summary [СРОК [МИНИМУМ]]]");
            err.println("Requests ПОРТ init-statuses [ПОРТ_ИСТОЧНИКА]");
            err.println("Requests ПОРТ set-status НОМЕР NEW|WAIT|DONE. Можно выбрать заявку 1 или 2.");
            err.println("Requests ПОРТ statuses СРОК [МИНИМУМ_ЗАЯВОК]. Целое от 1, по умолчанию 2.");
            err.println("Для add номер от 3. Сумма с точкой до сотых. Срок в формате ГГГГ-ММ-ДДTчч:мм:сс.");
            err.println("Для due и summary минимум включается. Денежные порог и минимум задайте без экспоненты, до 38 значащих цифр.");
            return 2;
        }
        String operation = args.length > 1 ? args[1] : "";
        try (var c = connect(port)) {
            switch (operation) {
                case "init-statuses" -> { } // Проверяет пустую цель до DDL.
                case "set-status", "statuses" -> requireStatuses(c);
                default -> openJournal(c);
            }
            c.setAutoCommit(false);
            try {
                command.execute(c, out);
                return 0;
            } catch (SQLException failure) {
                try {
                    c.rollback();
                } catch (SQLException rollback) {
                    failure.addSuppressed(rollback);
                }
                throw failure;
            }
        } catch (SQLException failure) {
            if (operation.equals("init-statuses")) {
                err.println("Не удалось подтвердить создание журнала. Каталог и таблицы могли сохраниться.");
                return 1;
            }
            err.println("Не удалось выполнить команду. Проверьте подключение, совместимость журнала и номера заявок.");
            return 1;
        }
    }

    public static void main(String[] args) {
        System.exit(run(args, new PrintStream(System.out, true, StandardCharsets.UTF_8),
                new PrintStream(System.err, true, StandardCharsets.UTF_8)));
    }
}
