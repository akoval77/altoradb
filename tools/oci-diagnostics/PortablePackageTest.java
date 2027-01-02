package org.altoradb.jdbc;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.Charset;
import java.nio.file.Path;
import java.sql.CallableStatement;
import java.sql.Connection;
import java.sql.SQLException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HexFormat;
import java.util.List;
import java.util.Locale;
import java.util.Objects;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static java.nio.charset.StandardCharsets.UTF_16LE;
import static org.altoradb.jdbc.StockSearchServerTest.*;
import static org.altoradb.jdbc.V7PeerTest.connect;

/** Separate C sessions publish, read and call the package. JDBC provides the reference. */
public final class PortablePackageTest {
    private static final String COMPILE = "alter package altora.stock_search compile body";
    private static final String INVALID = "BODY INVALID UNKNOWN_NAME 9 14";
    private static final String BAD = BODY.replace("select qty", "select missing_qty");
    private static final String CHANGED = BODY.replace("v_qty > 0", "v_qty >= 0")
            .replace("  procedure", "  n number := 0;\n  procedure")
            .replace("    p_id := null;", "    n := n + 1;\n    p_id := null;")
            .replace("    end loop;", """
                        end loop;
                        if n = 1 then
                          dbms_output.put_line('первый');
                        else
                          dbms_output.put_line('повтор');
                        end if;
                        dbms_output.put_line(p_status);""");
    private static String stage = "START";

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError();
    }

    private static void seed(int port) throws SQLException {
        stage = "JDBC SEED";
        try (var setup = connect(port, 12); var statement = setup.createStatement()) {
            setup.setAutoCommit(false);
            statement.execute("create table altora.stock (id number, qty number)");
            for (String row : new String[]{"1,0", "2,null", "3,7", "4,1", "4,2"}) {
                check(statement.executeUpdate("insert into altora.stock values (" + row + ")") == 1);
            }
            setup.commit();
        }
        System.out.println("JDBC COMMIT OK");
    }

    private record Client(Process client, BufferedReader replies) {
        String reply() throws Exception {
            var line = new FutureTask<String>(replies::readLine);
            var thread = new Thread(line);
            thread.setDaemon(true);
            thread.start();
            return line.get(10, TimeUnit.SECONDS);
        }

        void expect(String expected) throws Exception {
            check(expected.equals(reply()));
        }

        String request(String command) throws Exception {
            var input = client.getOutputStream();
            input.write((command + "\n").getBytes(US_ASCII));
            input.flush();
            return reply();
        }

        void command(String command, String expected) throws Exception {
            check(expected.equals(request(command)));
        }

        void prepare() throws Exception {
            command("PREPARE", "PREPARE OK 32767");
        }

        void release() throws Exception {
            command("RELEASE", "RELEASE OK");
        }

        void line(String expected) throws Exception {
            command("GET_LINE", "GET_LINE OK " + (expected == null ? "1" : "0") + text(expected));
        }

        void enable() throws Exception {
            command("ENABLE", "ENABLE OK");
            line(null);
        }

        void send(String step, String sql, String expected) throws Exception {
            byte[] text = sql.getBytes(UTF_8);
            stage = step + " " + text.length;
            var input = client.getOutputStream();
            input.write((text.length + "\n").getBytes(US_ASCII));
            input.write(text);
            input.flush();
            String message = "G " + text.length + " " + expected;
            expect(message);
            System.out.println(message);
        }
    }

    private static String text(String value) {
        if (value == null) return " 1 0";
        byte[] bytes = value.getBytes(UTF_8);
        return " 0 " + bytes.length + (bytes.length == 0 ? "" : " " + HexFormat.of().formatHex(bytes));
    }

    private static List<String> row(String... cells) {
        return Arrays.asList(cells); // DATA_LENGTH can be SQL NULL.
    }

    // Compare only inside the private pipe. Never include the response in a failure.
    private static void compareRows(Client dictionary, String command, int fields,
                                    List<List<String>> rows) throws Exception {
        var expected = new StringBuilder("OK ").append(rows.size()).append(' ').append(fields);
        for (var row : rows) {
            check(row.size() == fields);
            for (String value : row) expected.append(text(value));
        }
        dictionary.command(command, expected.toString());
    }

    private static void legacy(int port, Client dictionary) throws Exception {
        stage = "P4 LEGACY DICTIONARY";
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            rejected(observer, "select status from user_objects", "UNKNOWN_NAME");
            dictionary.command("USER_OBJECTS", "REJECTED UNKNOWN_NAME");
            rejected(observer, "select * from sys.all_source", "NO_TABLE");
            dictionary.command("SYS.ALL_SOURCE", "REJECTED NO_TABLE");
            try (var s = observer.createStatement();
                 var rows = s.executeQuery("select object_type from user_objects")) {
                check(rows.getMetaData().getPrecision(1) == 5 && !rows.next());
            }
            compareRows(dictionary, "USER_OBJECT_TYPE", 1, List.of());
        }
        System.out.println("P4 LEGACY DICTIONARY OK");
    }

    private static void rejected(Connection observer, String sql, String code) throws SQLException {
        try {
            observer.prepareStatement(sql).close();
            throw new AssertionError();
        } catch (V6Session.ServerError error) {
            check(code.equals(error.code()));
        }
    }

    private record Fragment(int line, int piece, String text) {}

    private static void source(Connection observer, String group, String part, String expected,
                               List<List<String>> result) throws SQLException {
        var pieces = new ArrayList<Fragment>();
        String sql = "select * from " + group + "_SOURCE where type='" + part + "'";
        try (var s = observer.createStatement(); var rows = s.executeQuery(sql)) {
            check(rows.getMetaData().getColumnCount() == 6);
            while (rows.next()) {
                check("ALTORA".equals(rows.getString(1)) && "STOCK_SEARCH".equals(rows.getString(2)));
                check(part.equals(rows.getString(3)));
                pieces.add(new Fragment(rows.getInt(4), rows.getInt(5), rows.getString(6)));
            }
        }
        if (expected == null) {
            check(pieces.isEmpty());
            return;
        }
        result.add(row("ALTORA", "STOCK_SEARCH", part, assemble(pieces, expected)));
    }

    private static String assemble(List<Fragment> pieces, String expected) {
        pieces.sort(Comparator.comparingInt(Fragment::line).thenComparingInt(Fragment::piece));
        var joined = new StringBuilder();
        int line = 0;
        int piece = 0;
        for (var fragment : pieces) {
            if (fragment.line() == line + 1) {
                line++;
                piece = 0;
            }
            check(line > 0 && fragment.line() == line && fragment.piece() == ++piece);
            check(fragment.text() != null && !fragment.text().isEmpty());
            joined.append(fragment.text());
        }
        String actual = joined.toString();
        check(Arrays.equals(actual.getBytes(UTF_8), expected.getBytes(UTF_8)));
        return actual;
    }

    private static void view(Connection observer, Client dictionary, String group, String view,
                             String order, int fields, List<List<String>> expected) throws Exception {
        String command = group + "_" + view;
        var actual = new ArrayList<List<String>>();
        try (var s = observer.createStatement();
             var rows = s.executeQuery("select * from " + command + order)) {
            var meta = rows.getMetaData();
            check(meta.getColumnCount() == fields);
            check(meta.getColumnName(1).equals(group.equals("USER") ? "SCHEMA_NAME" : "OWNER"));
            if (view.equals("OBJECTS")) check(meta.getPrecision(3) == 12 && meta.getPrecision(4) == 7);
            for (var wanted : expected) {
                check(rows.next());
                var values = new ArrayList<String>();
                for (int i = 1; i <= fields; i++) {
                    String value;
                    if (view.equals("ARGUMENTS") && i == 8) {
                        long length = rows.getLong(i);
                        boolean missing = rows.wasNull();
                        value = missing ? null : Long.toString(length);
                    } else {
                        value = rows.getString(i);
                        check(rows.wasNull() == (value == null));
                    }
                    check(Objects.equals(value, wanted.get(i - 1)));
                    values.add(value);
                }
                actual.add(values);
            }
            check(!rows.next());
        }
        compareRows(dictionary, command, fields, actual);
    }

    // Each command opens its own snapshot. No publication occurs between
    // the JDBC and C reads, or between the USER and SYS.ALL groups.
    private static void catalog(Connection observer, Client dictionary, String step,
                                boolean stock, String spec, String body) throws Exception {
        stage = "P4 DICTIONARY " + step;
        var objects = new ArrayList<List<String>>();
        var errors = new ArrayList<List<String>>();
        var procedures = new ArrayList<List<String>>();
        var arguments = new ArrayList<List<String>>();
        if (spec != null) {
            objects.add(row("ALTORA", "STOCK_SEARCH", "PACKAGE", "VALID"));
            procedures.add(row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE"));
            arguments.add(row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_LAST",
                    "1", "IN", "NUMBER", null));
            arguments.add(row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_ID",
                    "2", "OUT", "NUMBER", null));
            arguments.add(row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_STATUS",
                    "3", "OUT", "VARCHAR2", "16"));
        }
        if (body != null) {
            boolean invalid = BAD.equals(body);
            objects.add(row("ALTORA", "STOCK_SEARCH", "PACKAGE BODY", invalid ? "INVALID" : "VALID"));
            if (invalid) errors.add(row("ALTORA", "STOCK_SEARCH", "PACKAGE BODY", "9", "14", "UNKNOWN_NAME"));
        }
        if (stock) objects.add(row("ALTORA", "STOCK", "TABLE", "VALID"));
        for (String group : List.of("USER", "SYS.ALL")) {
            view(observer, dictionary, group, "OBJECTS", " order by object_type", 4, objects);
            var parts = new ArrayList<List<String>>();
            source(observer, group, "PACKAGE", spec, parts);
            source(observer, group, "PACKAGE BODY", body, parts);
            compareRows(dictionary, group + "_SOURCE", 4, parts);
            view(observer, dictionary, group, "ERRORS", "", 6, errors);
            view(observer, dictionary, group, "PROCEDURES", "", 3, procedures);
            view(observer, dictionary, group, "ARGUMENTS", " order by position", 8, arguments);
        }
        System.out.println(stage + " OK");
    }

    private static void valid(Connection observer) throws SQLException {
        try (var s = observer.createStatement();
             var rows = s.executeQuery("select object_type,status from user_objects " +
                     "where object_name='STOCK_SEARCH' order by object_type")) {
            for (String part : new String[]{"PACKAGE", "PACKAGE BODY"}) {
                check(rows.next() && part.equals(rows.getString(1)));
                check("VALID".equals(rows.getString(2)));
            }
            check(!rows.next());
        }
    }

    private static void fresh(int port, Client reader, String step) throws Exception {
        stage = step;
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            valid(observer);
            reader.enable();
            reader.prepare();
            try (var call = observer.prepareCall(CALL)) {
                register(call);
                compare(reader, call, 4L, 1L, "найден");
            }
            reader.line("первый");
            reader.line("найден");
            reader.line(null);
            reader.release();
        }
        System.out.println(step + " OK");
    }

    private static void emptyLine(Client reader) throws Exception {
        stage = "C EMPTY LINE";
        reader.enable();
        reader.command("PUT_EMPTY", "PUT_EMPTY OK");
        reader.line("");
        reader.line(null);
        System.out.println("C EMPTY LINE OK");
    }

    private static void sessions(Connection observer, Client a, Client b) throws Exception {
        stage = "C ENABLE";
        a.enable();
        b.enable();
        a.prepare();
        b.prepare();
        try (var call = observer.prepareCall(CALL)) {
            register(call);
            stage = "C OUT_CAPACITY";
            check("найден".getBytes(UTF_8).length == 12);
            a.command("SEARCH 4 11", "REJECTED OUT_CAPACITY");
            a.line(null);
            System.out.println("C OUT_CAPACITY OK");

            stage = "JDBC REPREPARE";
            compare(a, call, 4L, 1L, "найден", 12);
            System.out.println("JDBC REPREPARE OK");
            stage = "C SESSION B";
            compare(b, call, 4L, 1L, "найден", 12);
            b.line("первый");
            b.line("найден");
            b.line(null);

            stage = "C ROLLBACK";
            a.command("ROLLBACK", "ROLLBACK OK");
            compare(a, call, 4L, 1L, "найден", 12);
            a.line("первый");
            a.line("найден");
            a.line("повтор");
            a.line("найден");
            a.line(null);
            b.line(null);
        }
        a.release();
        b.release();
        System.out.println("C SESSIONS OK");
    }

    // The bind client returns application lengths and signed indicators.
    // Keep the legacy UTF-8 and i64 comparison path independent.
    private record BindClient(Client io, Charset encoding) {
        void command(String request, String expected) throws Exception {
            int end = request.indexOf(' ');
            String operation = end < 0 ? request : request.substring(0, end);
            stage = "C BIND " + encoding.name() + " " + operation;
            io.command(request, expected);
        }

        void sql(String sql, String expected) throws Exception {
            sendSql("SQL", sql, expected);
        }

        void prepareScalar(String sql) throws Exception {
            stage = "P4 SCALAR PREPARE " + encoding.name();
            sendSql("SCALAR", sql, "SCALAR OK");
        }

        void widenScalar() throws Exception {
            command("SCALAR_WIDE", "SCALAR_WIDE OK");
        }

        void scalar(Long key, Long expected, int width) throws Exception {
            check(width == 4 || width == 8);
            String fields = expected == null ? "-1 0 0" : "0 " + width + " 0 " + expected;
            command("SCALAR_EXEC " + (key == null ? "NULL" : key), "SCALAR OK " + fields);
        }

        private void sendSql(String operation, String sql, String expected) throws Exception {
            byte[] bytes = sql.getBytes(encoding);
            check(sql.equals(new String(bytes, encoding)));
            var input = io.client().getOutputStream();
            input.write((operation + " " + bytes.length + "\n").getBytes(US_ASCII));
            input.write(bytes);
            input.flush();
            io.expect(expected);
        }

        void prepare() throws Exception {
            command("SIGNATURE", "SIGNATURE OK 3");
            command("PREPARE", "PREPARE OK 32767");
        }

        // SQLT_STR sizes include the terminator. Omit the size to reuse the buffer.
        String size(int units) {
            return units == 0 ? "" : " " + units * (encoding.equals(UTF_16LE) ? 2 : 1);
        }

        String result(Long number, String value) {
            String fields = number == null ? " -1 0 0" : " 0 4 " + number;
            if (value == null) return fields + " -1 0";
            byte[] bytes = value.getBytes(encoding);
            return fields + " 0 " + bytes.length +
                    (bytes.length == 0 ? "" : " " + HexFormat.of().formatHex(bytes));
        }

        void compare(CallableStatement call, Long last, Long expected, String status, int units)
                throws Exception {
            stage = "JDBC BIND REFERENCE";
            search(call, last, expected, status);
            long id = call.getLong(2);
            boolean missing = call.wasNull();
            String text = call.getString(3);
            check(!call.wasNull());
            command("SEARCH " + (last == null ? "NULL" : last) + size(units),
                    "SEARCH OK" + result(missing ? null : id, text));
        }

        void line(String expected, int units) throws Exception {
            command("GET_LINE" + size(units), "GET_LINE OK" +
                    result(expected == null ? 1L : 0L, expected));
        }

        void line(String expected) throws Exception {
            line(expected, 0);
        }

        void output() throws Exception {
            command("PUT_LINE", "PUT_LINE OK");
            line("");
            line(null);
            String hex = HexFormat.of().formatHex("ёж".getBytes(encoding));
            command("PUT_LINE " + hex, "PUT_LINE OK");
            line("ёж");
            line(null);
        }
    }

    // Capture the JDBC snapshot before the first F. Read C values solely
    // from the private pipe, including the bytes of numeric Define arrays.
    private static final class DefineCursor {
        private final BindClient client;
        private final List<List<String>> reference = new ArrayList<>();
        private final List<List<String>> received = new ArrayList<>();
        private final boolean[] numeric;
        private final String part;

        DefineCursor(Connection observer, BindClient client, String command) throws Exception {
            this(observer, client, command, null);
        }

        DefineCursor(Connection observer, BindClient client, String command, String name) throws Exception {
            this.client = client;
            part = command.equals("SPEC") ? "PACKAGE" : "PACKAGE BODY";
            stage = "P4 DEFINE " + command + " " + client.encoding().name();
            String sql = switch (command) {
                case "ERRORS" -> "select * from user_errors";
                case "ARGUMENTS" -> "select * from user_arguments order by position";
                case "SPEC" -> "select * from user_source where type='PACKAGE' order by line";
                case "BODY", "EXECUTE" -> "select * from user_source where type='PACKAGE BODY' order by line";
                default -> throw new AssertionError();
            };
            if (name != null) {
                sql = switch (command) {
                    case "ERRORS" -> sql;
                    case "ARGUMENTS" -> "select * from user_arguments where package_name='" +
                            name + "' order by position";
                    case "BODY", "EXECUTE" -> "select * from user_source where name='" +
                            name + "' order by line";
                    default -> throw new AssertionError();
                };
            }
            try (var s = observer.createStatement(); var rows = s.executeQuery(sql)) {
                var meta = rows.getMetaData();
                numeric = new boolean[meta.getColumnCount()];
                var description = new StringBuilder("META ").append(numeric.length);
                for (int i = 0; i < numeric.length; i++) {
                    numeric[i] = meta.getColumnType(i + 1) == java.sql.Types.NUMERIC;
                    byte[] columnName = meta.getColumnName(i + 1).getBytes(client.encoding());
                    description.append(' ').append(columnName.length).append(' ').append(HexFormat.of().formatHex(columnName));
                }
                while (rows.next()) {
                    var values = new ArrayList<String>();
                    for (int i = 1; i <= numeric.length; i++) {
                        String value = rows.getString(i);
                        check(rows.wasNull() == (value == null));
                        values.add(value);
                    }
                    reference.add(values);
                }
                if (command.equals("EXECUTE")) client.io().command(command, "EXECUTE OK");
                else if (name != null) client.sql(sql, description.toString());
                else client.io().command(command, description.toString());
            }
        }

        boolean fetch(int limit) throws Exception {
            String[] tokens = client.io().request("FETCH " + limit).split(" ");
            int count = Math.min(limit, reference.size() - received.size());
            int end = received.size() + count;
            check("FETCH".equals(tokens[0]) && Integer.parseInt(tokens[1]) == (count < limit ? 100 : 0));
            check(Integer.parseInt(tokens[2]) == count && Integer.parseInt(tokens[3]) == end);
            int at = 4;
            while (received.size() < end) {
                var expected = reference.get(received.size());
                var actual = new ArrayList<String>();
                for (int i = 0; i < numeric.length; i++) {
                    int indicator = Integer.parseInt(tokens[at++]);
                    int length = Integer.parseInt(tokens[at++]);
                    if (expected.get(i) == null) {
                        check(indicator == -1 && length == 0);
                        actual.add(null);
                    } else {
                        check(indicator == 0);
                        byte[] bytes = length == 0 ? new byte[0] : HexFormat.of().parseHex(tokens[at++]);
                        check(length == bytes.length);
                        if (numeric[i]) {
                            check(length == Long.BYTES);
                            actual.add(Long.toString(ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN).getLong()));
                        } else {
                            check(Arrays.equals(bytes, expected.get(i).getBytes(client.encoding())));
                            actual.add(new String(bytes, client.encoding()));
                        }
                    }
                }
                check(actual.equals(expected));
                received.add(actual);
            }
            check(at == tokens.length);
            return count == limit;
        }

        List<List<String>> read(boolean release) throws Exception {
            while (fetch(2)) {
                // An exact multiple ends with one additional empty F.
            }
            if (release) client.io().command("RELEASE_SELECT", "RELEASE_SELECT OK");
            return received;
        }

        // NAME selects both parts, also when another package shares the schema.
        void sources(ApiPackage pkg, String body, boolean release) throws Exception {
            var specPieces = new ArrayList<Fragment>();
            var bodyPieces = new ArrayList<Fragment>();
            for (var cells : read(release)) {
                check(cells.get(0).equals("ALTORA") && cells.get(1).equals(pkg.name()));
                var pieces = switch (cells.get(2)) {
                    case "PACKAGE" -> specPieces;
                    case "PACKAGE BODY" -> bodyPieces;
                    default -> throw new AssertionError();
                };
                pieces.add(new Fragment(Integer.parseInt(cells.get(3)), Integer.parseInt(cells.get(4)),
                        cells.get(5)));
            }
            assemble(specPieces, pkg.sql(SPEC));
            assemble(bodyPieces, pkg.sql(body));
        }

        String source(String expected, boolean release) throws Exception {
            return source("STOCK_SEARCH", expected, release);
        }

        String source(String name, String expected, boolean release) throws Exception {
            var pieces = new ArrayList<Fragment>();
            for (var cells : read(release)) {
                check(cells.get(0).equals("ALTORA") && cells.get(1).equals(name));
                check(cells.get(2).equals(part));
                pieces.add(new Fragment(Integer.parseInt(cells.get(3)), Integer.parseInt(cells.get(4)),
                        cells.get(5)));
            }
            return assemble(pieces, expected);
        }
    }

    private static void defineInvalid(Connection observer, BindClient client) throws Exception {
        var errors = new DefineCursor(observer, client, "ERRORS").read(true);
        check(errors.equals(List.of(row("ALTORA", "STOCK_SEARCH", "PACKAGE BODY", "9", "14", "UNKNOWN_NAME"))));
        var error = errors.get(0);
        int line = Integer.parseInt(error.get(3));
        int position = Integer.parseInt(error.get(4));
        String body = new DefineCursor(observer, client, "BODY").source(BAD, true);
        String target = body.lines().skip(line - 1).findFirst().orElseThrow();
        check(target.startsWith("missing_qty ", target.offsetByCodePoints(0, position - 1)));
    }

    private static void defineCall(Connection observer, BindClient client, long expected) throws Exception {
        check(new DefineCursor(observer, client, "ERRORS").read(true).isEmpty());
        var arguments = new DefineCursor(observer, client, "ARGUMENTS").read(true);
        check(arguments.equals(List.of(
                row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_LAST", "1", "IN", "NUMBER", null),
                row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_ID", "2", "OUT", "NUMBER", null),
                row("ALTORA", "STOCK_SEARCH", "FIRST_AVAILABLE", "P_STATUS", "3", "OUT", "VARCHAR2", "16"))));
        client.io().command("PREPARE", "PREPARE OK");
        try (var call = observer.prepareCall(CALL)) {
            register(call);
            client.compare(call, 4L, expected, "найден", 0);
        }
    }

    private static void bindSessions(Connection observer, BindClient a, BindClient b)
            throws Exception {
        try (var call = observer.prepareCall(CALL)) {
            register(call);
            for (var c : List.of(a, b)) {
                c.command("SEARCH 4", "REJECTED STALE_PACKAGE");
                c.command("SEARCH 4", "INPUT");
                c.command("RELEASE", "RELEASE OK");
                c.prepare();
                c.command("ENABLE", "ENABLE OK");
                c.line(null);
                c.command("SEARCH 4" + c.size(12), "REJECTED OUT_CAPACITY");
                c.line(null);
            }

            System.out.println("P4 BIND STALE_PACKAGE OK");
            // Keep A's first pair unread until after rollback and a second call.
            // A successful partial read would let the next PUT_LINE drop the tail.
            a.compare(call, 4L, 1L, "найден", 13);
            a.command("GET_LINE" + a.size(12), "REJECTED OUT_CAPACITY");
            b.compare(call, 4L, 1L, "найден", 13);
            b.command("GET_LINE" + b.size(12), "REJECTED OUT_CAPACITY");
            b.line("первый", 13);
            b.line("найден");
            b.line(null);

            a.command("ROLLBACK", "ROLLBACK OK");
            a.compare(call, 4L, 1L, "найден", 0);
            a.line("первый", 13);
            a.line("найден");
            a.line("повтор");
            a.line("найден");
            a.line(null);
            b.line(null);
            System.out.println("P4 BIND OUT_CAPACITY OK");
            a.output();
            b.output();
        }
        System.out.println("P4 BIND SESSIONS OK");
    }

    private static void reopenedBindings(int port, BindClient a, BindClient b) throws Exception {
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            valid(observer);
            signature(observer);
            try (var call = observer.prepareCall(CALL)) {
                register(call);
                for (var c : List.of(a, b)) {
                    c.prepare();
                    c.command("ENABLE", "ENABLE OK");
                    c.line(null);
                    c.compare(call, 4L, 1L, "найден", 0);
                    c.line("первый");
                    c.line("найден");
                    c.line(null);
                }
            }
        }
        System.out.println("P4 BIND REOPEN OK");
    }

    private static void signature(Connection observer) throws SQLException {
        stage = "JDBC ARGUMENTS";
        try (var s = observer.createStatement();
             var rows = s.executeQuery("select object_name, argument_name, data_type, data_length " +
                     "from user_arguments where package_name='STOCK_SEARCH' order by position")) {
            for (String name : new String[]{"P_LAST", "P_ID", "P_STATUS"}) {
                check(rows.next() && "FIRST_AVAILABLE".equals(rows.getString(1)));
                check(name.equals(rows.getString(2)));
                boolean text = name.equals("P_STATUS");
                check((text ? "VARCHAR2" : "NUMBER").equals(rows.getString(3)));
                long width = rows.getLong(4);
                boolean missing = rows.wasNull();
                check(text ? !missing && width == 16 : missing);
            }
            check(!rows.next());
        }
    }

    private static void compare(Client reader, CallableStatement call, Long last,
                                Long expected, String status) throws Exception {
        compare(reader, call, last, expected, status, null);
    }

    private static void compare(Client reader, CallableStatement call, Long last,
                                Long expected, String status, Integer capacity) throws Exception {
        search(call, last, expected, status);
        long id = call.getLong(2);
        boolean missing = call.wasNull();
        String value = call.getString(3);
        boolean nullStatus = call.wasNull();
        check(nullStatus == (value == null));
        String result = "SEARCH OK " + (missing ? "1 0 " : "0 8 ") + id + text(value);
        String command = "SEARCH " + (last == null ? "NULL" : last);
        reader.command(capacity == null ? command : command + " " + capacity, result);
    }

    private static void repeated(Client reader, Connection observer, CallableStatement call)
            throws Exception {
        stage = "P4 REUSE";
        compare(reader, call, 4L, 3L, "найден");
        compare(reader, call, 2L, null, "нет");
        compare(reader, call, null, null, "нет");
        compare(reader, call, 4L, 3L, "найден");
        try (var s = observer.createStatement()) {
            String remove = "delete from altora.stock where id=2";
            String restore = "insert into altora.stock values (2,null)";
            stage = "P4 DELETE";
            check(s.executeUpdate(remove) == 1);
            observer.commit();
            compare(reader, call, 4L, null, "пропуск");

            stage = "P4 DUPLICATE";
            check(s.executeUpdate(restore) == 1);
            check(s.executeUpdate("insert into altora.stock values (2,1)") == 1);
            observer.commit();
            compare(reader, call, 4L, null, "дубль");

            stage = "P4 RESTORE";
            check(s.executeUpdate(remove) == 2);
            check(s.executeUpdate(restore) == 1);
            observer.commit();
            compare(reader, call, 4L, 3L, "найден");
        }
        System.out.println("P4 REUSE OK");
    }

    private static void limit(Client reader) throws Exception {
        stage = "C PLAN LIMIT";
        for (int i = 0; i < 16; i++) reader.prepare();
        reader.command("PREPARE", "REJECTED STATEMENT_LIMIT");
        reader.release();
        reader.prepare();
        for (int i = 0; i < 16; i++) reader.release();
        System.out.println("C STATEMENT_LIMIT OK");
    }

    private static void publish(int port, Client writer, Client reader, Client dictionary)
            throws Exception {
        stage = "JDBC OBSERVER";
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            catalog(observer, dictionary, "EMPTY", false, null, null);
            seed(port);
            catalog(observer, dictionary, "SEEDED", true, null, null);
            writer.send("SPECIFICATION", SPEC, "SPECIFICATION VALID");
            catalog(observer, dictionary, "SPECIFICATION", true, SPEC, null);
            writer.send("BAD BODY", BAD, INVALID);
            catalog(observer, dictionary, "INVALID", true, SPEC, BAD);
            writer.send("COMPILE INVALID", COMPILE, INVALID);
            catalog(observer, dictionary, "COMPILE INVALID", true, SPEC, BAD);
            writer.send("DUPLICATE", SPEC, "REJECTED PACKAGE_EXISTS");

            stage = "C INVALID";
            reader.command("PREPARE", "REJECTED INVALID_PACKAGE");
            System.out.println("C INVALID_PACKAGE");
            stage = "JDBC INVALID";
            try {
                observer.prepareCall(CALL).close();
                throw new AssertionError();
            } catch (V6Session.ServerError e) {
                check("INVALID_PACKAGE".equals(e.code()));
            }
            System.out.println("JDBC INVALID_PACKAGE");
        }
    }

    private static void replace(Client dictionary, Client writer) throws Exception {
        stage = "P4 FIRST FETCH";
        dictionary.command("OPEN_SOURCE", "OPEN_SOURCE OK");
        dictionary.command("FETCH_SOURCE", "FETCH_SOURCE OK 1");
        writer.send("REPLACE", CHANGED, "BODY VALID");
        stage = "P4 OLD CURSOR";
        compareRows(dictionary, "READ_SOURCE", 4,
                List.of(row("ALTORA", "STOCK_SEARCH", "PACKAGE BODY", BODY)));
        dictionary.command("CLOSE_SOURCE", "CLOSE_SOURCE OK");
        stage = "P4 REEXECUTE";
        dictionary.command("OPEN_SOURCE", "OPEN_SOURCE OK");
        compareRows(dictionary, "READ_SOURCE", 4,
                List.of(row("ALTORA", "STOCK_SEARCH", "PACKAGE BODY", CHANGED)));
        dictionary.command("CLOSE_SOURCE", "CLOSE_SOURCE OK");
        dictionary.command("RELEASE_SOURCE", "RELEASE_SOURCE OK");
        System.out.println("P4 CURSOR REUSE OK");
    }

    private static void repair(int port, String caller, Client writer, Client reader,
                               Client dictionary, BindClient a, BindClient b,
                               List<BindClient> defines) throws Exception {
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            catalog(observer, dictionary, "REOPEN INVALID", true, SPEC, BAD);
            for (var c : List.of(a, b)) {
                c.command("SIGNATURE", "SIGNATURE OK 3");
                c.command("PREPARE", "REJECTED INVALID_PACKAGE");
            }
            System.out.println("P4 BIND INVALID_PACKAGE OK");
            for (var client : defines) defineInvalid(observer, client);
            System.out.println("P4 DEFINE UNKNOWN_NAME 9 14 OK");
            writer.send("REPAIR", BODY, "BODY VALID");
            catalog(observer, dictionary, "REPAIR", true, SPEC, BODY);
            writer.send("COMPILE VALID", COMPILE, "BODY VALID");
            catalog(observer, dictionary, "COMPILE VALID", true, SPEC, BODY);
            signature(observer);
            stage = "C PREPARE";
            reader.prepare();
            stage = "JDBC FIRST";
            try (var call = observer.prepareCall(CALL)) {
                register(call);
                repeated(reader, observer, call);
                for (var c : List.of(a, b)) {
                    c.prepare();
                    c.compare(call, 4L, 3L, "найден", 0);
                    c.compare(call, 2L, null, "нет", 0);
                    c.compare(call, null, null, "нет", 0);
                    c.compare(call, 4L, 3L, "найден", 0);
                }
                System.out.println("P4 BIND REUSE OK");
                var snapshots = new ArrayList<DefineCursor>();
                for (var client : defines) {
                    defineCall(observer, client, 3L);
                    var snapshot = new DefineCursor(observer, client, "BODY");
                    check(snapshot.fetch(1));
                    snapshots.add(snapshot);
                }
                replace(dictionary, writer);
                for (var snapshot : snapshots) {
                    var client = snapshot.client;
                    stage = "P4 DEFINE OLD CURSOR";
                    snapshot.source(BODY, false);
                    new DefineCursor(observer, client, "EXECUTE").source(CHANGED, true);
                    client.command("SEARCH 4", "REJECTED STALE_PACKAGE");
                    client.command("RELEASE", "RELEASE OK");
                    defineCall(observer, client, 1L);
                }
                System.out.println("P4 DEFINE CURSOR REUSE OK");
                stage = "C STALE";
                reader.command("SEARCH 4", "REJECTED STALE_PACKAGE");
                reader.release();
                System.out.println("C STALE_PACKAGE");
                stage = "JDBC STALE";
                stale(call);
                System.out.println("JDBC STALE_PACKAGE");
            }
            catalog(observer, dictionary, "REPLACED", true, SPEC, CHANGED);
            bindSessions(observer, a, b);
            client(caller, port, true, other -> sessions(observer, reader, other));
        }
    }

    private static void boundary(int port, Client writer, Client dictionary, String definer) throws Exception {
        // Split before a multibyte letter, then inside CRLF, then in a long comment.
        int at = SPEC.indexOf(" as ") + 4;
        String head = SPEC.substring(0, at) + "\r\n\r\n/*" + "x".repeat(3997)
                + "ё*/\r/*" + "y".repeat(3995) + "*/\r\n/*";
        String tail = "*/\n" + SPEC.substring(at);
        String ddl = head + "z".repeat(65536 - (head + tail).getBytes(UTF_8).length) + tail;
        check(ddl.getBytes(UTF_8).length == 65536);
        writer.send("P4 BOUNDARY", ddl, "SPECIFICATION VALID");
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            catalog(observer, dictionary, "BOUNDARY", false, ddl, null);
            bindings(definer, port, (a, b) -> {
                for (var client : List.of(a, b)) new DefineCursor(observer, client, "SPEC").source(ddl, true);
            });
            System.out.println("P4 DEFINE BOUNDARY 65536 OK");
        }
    }

    private record ApiPackage(String name) {
        String sql(String template) {
            return template.replace("stock_search", name.toLowerCase(Locale.ROOT));
        }

        String block() {
            return sql(CALL).replace("?, ?, ?", ":p_last, :p_id, :p_status");
        }

        void prepare(Connection observer, BindClient client) throws Exception {
            var args = new DefineCursor(observer, client, "ARGUMENTS", name).read(true);
            check(args.equals(List.of(
                    row("ALTORA", name, "FIRST_AVAILABLE", "P_LAST", "1", "IN", "NUMBER", null),
                    row("ALTORA", name, "FIRST_AVAILABLE", "P_ID", "2", "OUT", "NUMBER", null),
                    row("ALTORA", name, "FIRST_AVAILABLE", "P_STATUS", "3", "OUT", "VARCHAR2", "16"))));
            stage = "P4 API PREPARE";
            client.sql(block(), "PREPARE OK");
        }

        void read(Connection observer, BindClient client, String body) throws Exception {
            new DefineCursor(observer, client, "BODY", name).sources(this, body, true);
        }
    }

    private static void apiOutput(BindClient client, String first) throws Exception {
        client.line(first);
        client.line("найден");
        client.line(null);
    }

    private static void apiPublish(Connection observer, ApiPackage pkg, BindClient a, BindClient b)
            throws Exception {
        stage = "P4 API SPEC";
        a.sql(pkg.sql(SPEC), "SPECIFICATION VALID");
        stage = "P4 API BAD";
        a.sql(pkg.sql(BAD), INVALID);
        stage = "P4 API COMPILE";
        a.sql(pkg.sql(COMPILE), INVALID);
        for (var c : List.of(a, b)) {
            var errors = new DefineCursor(observer, c, "ERRORS", pkg.name()).read(true);
            check(errors.equals(List.of(row("ALTORA", pkg.name(), "PACKAGE BODY", "9", "14", "UNKNOWN_NAME"))));
            pkg.read(observer, c, BAD);
            stage = "P4 API INVALID";
            c.sql(pkg.block(), "REJECTED INVALID_PACKAGE");
        }
        System.out.println("P4 API UNKNOWN_NAME 9 14 OK");
        stage = "P4 API BODY";
        a.sql(pkg.sql(BODY), "BODY VALID");
        a.sql(pkg.sql(COMPILE), "BODY VALID");
        try (var call = observer.prepareCall(pkg.sql(CALL))) {
            register(call);
            for (var c : List.of(a, b)) {
                check(new DefineCursor(observer, c, "ERRORS", pkg.name()).read(true).isEmpty());
                pkg.prepare(observer, c);
                c.compare(call, 4L, 3L, "найден", 0);
                c.compare(call, 2L, null, "нет", 0);
                c.compare(call, null, null, "нет", 0);
            }
            var old = new DefineCursor(observer, a, "BODY", pkg.name());
            check(old.fetch(2));
            stage = "P4 API REPLACE";
            b.sql(pkg.sql(CHANGED), "BODY VALID");
            old.sources(pkg, BODY, false);
            new DefineCursor(observer, a, "EXECUTE", pkg.name()).sources(pkg, CHANGED, true);
            pkg.read(observer, b, CHANGED);
            stale(call);
        }
        for (var c : List.of(a, b)) {
            c.command("SEARCH 4", "REJECTED STALE_PACKAGE");
            c.io().release();
            pkg.prepare(observer, c);
        }
        try (var call = observer.prepareCall(pkg.sql(CALL))) {
            register(call);
            a.compare(call, 4L, 1L, "найден", 0);
            b.line(null);
            b.compare(call, 4L, 1L, "найден", 0);
            apiOutput(b, "первый");
            apiOutput(a, "первый");
            a.compare(call, 4L, 1L, "найден", 0);
            apiOutput(a, "повтор");
            b.line(null);
        }
        a.io().release();
        b.io().release();
        System.out.println("P4 API CURSOR STALE_PACKAGE OUTPUT OK");
    }

    private static void apiSessions(int port, String definer, boolean reopen) throws Exception {
        var packages = List.of(new ApiPackage("STOCK_SEARCH"), new ApiPackage("INVENTORY_LOOKUP"));
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            bindings(definer, port, (a, b) -> {
                for (var c : List.of(a, b)) {
                    c.command("ENABLE", "ENABLE OK");
                    c.line(null);
                }
                if (!reopen) {
                    // Run the entire route in both profiles, keeping the same
                    // connections and package state across the second install.
                    apiPublish(observer, packages.get(0), a, b);
                    apiPublish(observer, packages.get(1), b, a);
                }
                for (var pkg : packages) {
                    try (var call = observer.prepareCall(pkg.sql(CALL))) {
                        register(call);
                        for (var c : List.of(a, b)) {
                            pkg.read(observer, c, CHANGED);
                            pkg.prepare(observer, c);
                            c.compare(call, 4L, 1L, "найден", 0);
                            apiOutput(c, reopen ? "первый" : "повтор");
                            c.io().release();
                        }
                    }
                }
            });
        }
        System.out.println(reopen ? "P4 API REOPEN 2 OK" : "P4 API PACKAGES 2 OK");
    }

    private static void api(String server, String definer, String db) throws Exception {
        stage = "P4 API CREATE";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db,
                "--allow-package-ddl", "--package-dictionary"), port -> {
            seed(port);
            apiSessions(port, definer, false);
        });
        stage = "P4 API OPEN";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--open-typed", db,
                "--allow-package-ddl", "--package-dictionary"),
                port -> apiSessions(port, definer, true));
    }

    // A and B share one C process, one profile, and one environment. USE
    // selects the client's buffer set. Only Execute may choose an owner.
    private static void step(BindClient c, String command) throws Exception {
        c.command(command, command + " OK");
    }

    private static void savepoints(BindClient c) throws Exception {
        stage = "P4 SESSIONS SAVEPOINT";
        step(c, "USE A");
        c.command("SAVEPOINT S_1$", "TX OK");
        step(c, "USE B");
        c.command("ROLLBACK TO s_1$", "TX REJECTED NO_SAVEPOINT");
        c.command("SAVEPOINT s_1$", "TX OK");
        step(c, "USE A");
        c.command("SAVEPOINT select", "TX REJECTED SYNTAX");
        c.command("SAVEPOINT SAVEPOINT", "TX OK");
        String longest = "x".repeat(30);
        c.command("SAVEPOINT " + longest, "TX OK");
        c.command("ROLLBACK TO " + longest, "TX OK");
        c.command("ROLLBACK TO savepoint", "TX OK");
        c.command("ROLLBACK TO " + longest, "TX REJECTED NO_SAVEPOINT");
        c.command("ROLLBACK TO s_1$", "TX OK");
        c.command("ROLLBACK TO S_1$", "TX OK");
        c.command("ROLLBACK TO SAVEPOINT", "TX REJECTED NO_SAVEPOINT");

        stage = "P4 SESSIONS SAVEPOINT LIMIT";
        // S_1$ survived. Move the second point to the tail at full capacity.
        for (int i = 1; i < 256; i++) c.command("SAVEPOINT pt" + i, "TX OK");
        c.command("SAVEPOINT extra", "TX REJECTED SAVEPOINT_LIMIT");
        c.command("SAVEPOINT PT1", "TX OK");
        c.command("ROLLBACK TO pt255", "TX OK");
        c.command("ROLLBACK TO pt1", "TX REJECTED NO_SAVEPOINT");
        c.command("ROLLBACK TO PT2", "TX OK");
        c.command("COMMIT", "TX OK");
        c.command("ROLLBACK TO pt2", "TX REJECTED NO_SAVEPOINT");
        c.command("ROLLBACK TO s_1$", "TX REJECTED NO_SAVEPOINT");
        step(c, "USE B");
        c.command("ROLLBACK TO S_1$", "TX OK");
        c.command("ROLLBACK", "TX OK");
        c.command("ROLLBACK TO s_1$", "TX REJECTED NO_SAVEPOINT");
    }

    private static void enableBoth(BindClient c) throws Exception {
        for (String use : List.of("USE A", "USE B")) {
            step(c, use);
            step(c, "ENABLE");
            c.line(null);
        }
    }

    private static void publishDeferred(Connection observer, BindClient c) throws Exception {
        step(c, "USE A");
        stage = "P4 SESSIONS SPEC";
        c.sql(SPEC, "SPECIFICATION VALID");
        stage = "P4 SESSIONS BAD";
        c.sql(BAD, INVALID);
        step(c, "USE B");
        defineInvalid(observer, c);
        // First observe A's error on B. Recompile separately to compare
        // the JDBC warning without overwriting evidence from the C DDL.
        stage = "P4 SESSIONS WARNING";
        try (var s = observer.createStatement()) {
            check(!s.execute(COMPILE) && s.getUpdateCount() == 0);
            var warning = s.getWarnings();
            check(warning != null && "01000".equals(warning.getSQLState()));
            check(warning.getNextWarning() == null);
            check("PACKAGE BODY INVALID UNKNOWN_NAME (строка 9, столбец 14)".equals(warning.getMessage()));
        }
        step(c, "USE A");
        stage = "P4 SESSIONS BODY";
        c.sql(BODY, "BODY VALID");
        valid(observer);
        check(new DefineCursor(observer, c, "ERRORS").read(true).isEmpty());
        step(c, "PREPARE");
        step(c, "USE B");
        step(c, "PREPARE");
        step(c, "INVALID_A");
        step(c, "USE A");
        try (var old = observer.prepareCall(CALL)) {
            register(old);
            c.compare(old, 4L, 3L, "найден", 0);
            c.line(null);
            var snapshot = new DefineCursor(observer, c, "BODY");
            check(snapshot.fetch(1));
            step(c, "USE B");
            stage = "P4 SESSIONS REPLACE";
            c.sql(CHANGED, "BODY VALID");
            step(c, "USE A");
            snapshot.source(BODY, false);
            new DefineCursor(observer, c, "EXECUTE").source(CHANGED, true);
            stale(old);
            c.command("SEARCH 4", "REJECTED STALE_PACKAGE");
            step(c, "RELEASE");
        }
    }

    private static void twoOwners(Connection observer, BindClient c, boolean reopen) throws Exception {
        enableBoth(c);
        if (reopen) {
            stage = "P4 SESSIONS RECOVERY";
            valid(observer);
            new DefineCursor(observer, c, "BODY").source(CHANGED, true);
            step(c, "PREPARE");
            step(c, "INVALID_A");
        } else {
            publishDeferred(observer, c);
        }
        // On the create path B's registration predates the new body.
        // Keep B unassigned while A transacts across a dictionary cursor.
        step(c, "USE A");
        try (var call = observer.prepareCall(CALL)) {
            register(call);
            c.line(null);
            step(c, "PREPARE");
            var args = new DefineCursor(observer, c, "ARGUMENTS");
            check(args.fetch(1));
            c.command("SAVEPOINT keep", "TX OK");
            c.compare(call, 4L, 1L, "найден", 0);
            c.command("ROLLBACK TO KEEP", "TX OK");
            apiOutput(c, "первый");
            c.command("COMMIT", "TX OK");
            c.command("ROLLBACK", "TX OK");
            check(args.read(true).size() == 3);
            c.compare(call, 4L, 1L, "найден", 0);
            apiOutput(c, "повтор");
            step(c, "USE B");
            c.command("ROLLBACK TO keep", "TX REJECTED NO_SAVEPOINT");
            c.compare(call, 4L, 1L, "найден", 0);
            step(c, "OWNER_A");
            step(c, "USE A");
            c.line(null);
            step(c, "USE B");
            apiOutput(c, "первый");
            c.compare(call, 4L, 1L, "найден", 0);
            apiOutput(c, "повтор");
            step(c, "RELOGIN_B");
            step(c, "ENABLE");
            c.line(null);
            step(c, "PREPARE");
            c.compare(call, 4L, 1L, "найден", 0);
            apiOutput(c, "первый");
            step(c, "RELEASE");
            step(c, "USE A");
            c.compare(call, 4L, 1L, "найден", 0);
            apiOutput(c, "повтор");
            step(c, "RELEASE");
        }
    }

    // Same SQL as StockReserveServerTest. Its private JDBC fixtures are
    // deliberately not part of the portable client's build contract.
    private static final class Reserve {
        private static final String SIGNATURE = "procedure place(p_request in number, p_id in number, "
                + "p_need in number, p_changed out number, p_free out number, p_status out varchar2(16))";
        private static final String SPEC = "create package altora.reserve_api as " + SIGNATURE + "; end;";
        private static final String BODY = """
                create or replace package body altora.reserve_api as
                  @signature@ as
                    v_bin altora.stock_balance%rowtype;
                    v_qty number;
                    v_old number;
                    v_new number;
                    v_zone altora.stock_hold.zone%type;
                    v_count number;
                  begin
                    p_changed := 0;
                    p_free := null;
                    if p_request is null or p_request <= 0 or p_id is null or p_id <= 0
                       or p_need is null or p_need <= 0 then
                      p_status := 'ввод';
                    else
                      select * into v_bin from altora.stock_balance where id = p_id;
                      if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
                         or v_bin.held < 0 or v_bin.held > v_bin.qty then
                        p_status := 'сверка';
                      elsif v_bin.qty - v_bin.held < p_need then
                        p_status := 'мало';
                      elsif v_bin.zone is null then
                        p_status := 'без зоны';
                      else
                        v_qty := v_bin.qty;
                        v_old := v_bin.held;
                        v_zone := v_bin.zone;
                        v_new := v_old + p_need;
                        update altora.stock_balance set held = v_new
                          where id = p_id and qty = v_qty and held = /* прежнее */ v_old and zone = v_zone;
                        v_count := sql%rowcount;
                        p_changed := v_count;
                        if v_count = 0 then
                          p_status := 'повтор';
                        else
                          insert into altora.stock_hold values (p_request, p_id, p_need, v_zone);
                          p_free := v_qty - v_new;
                          p_status := 'резерв';
                        end if;
                      end if;
                    end if;
                  exception
                    when no_data_found then p_status := 'пропуск';
                  end place;
                end reserve_api;
                """.replace("@signature@", SIGNATURE);
        private static final String CALL = "begin altora.reserve_api.place(?, ?, ?, ?, ?, ?); end;";

        static void ddl(java.sql.Statement s, String sql) throws SQLException {
            check(!s.execute(sql) && s.getUpdateCount() == 0 && s.getWarnings() == null);
        }

        static void seedTables(Connection observer) throws SQLException {
            try (var s = observer.createStatement()) {
                ddl(s, "create table altora.stock_balance(id number primary key, "
                        + "qty number, held number, zone varchar2(16))");
                ddl(s, "create table altora.stock_hold(request_id number primary key, "
                        + "stock_id number not null, need number not null, zone varchar2(16) not null)");
                check(s.executeUpdate("insert into altora.stock_balance values (1,7,0,'юг')") == 1);
                observer.commit();
            }
        }

        static void seed(Connection observer) throws SQLException {
            stage = "P4 SESSIONS RESERVE SEED";
            seedTables(observer);
            try (var s = observer.createStatement()) {
                ddl(s, SPEC);
                ddl(s, BODY);
            }
            state(observer, false);
        }

        static void state(Connection observer, boolean held) throws SQLException {
            stage = "P4 SESSIONS RESERVE VISIBILITY";
            try (var s = observer.createStatement();
                 var rows = s.executeQuery("select * from altora.stock_balance order by id")) {
                check(rows.next() && "1".equals(rows.getString(1)) && "7".equals(rows.getString(2)));
                check((held ? "3" : "0").equals(rows.getString(3)) && "юг".equals(rows.getString(4)));
                check(!rows.next());
            }
            try (var s = observer.createStatement();
                 var rows = s.executeQuery("select * from altora.stock_hold order by request_id")) {
                if (held) {
                    check(rows.next() && "201".equals(rows.getString(1)) && "1".equals(rows.getString(2)));
                    check("3".equals(rows.getString(3)) && "юг".equals(rows.getString(4)));
                }
                check(!rows.next());
            }
        }

        static void run(Connection observer, BindClient c) throws Exception {
            step(c, "USE A");
            step(c, "ENABLE");
            c.line(null);
            step(c, "USE B");
            step(c, "RESERVE");
            c.command("PLACE 201 1 3", "PLACE OK 0 4 1" + c.result(4L, "резерв"));
            state(observer, false);
            c.command("PLACE 202 1 5", "PLACE OK 0 4 0" + c.result(null, "мало"));
            state(observer, false);
            // Longest command line, plus 14 UTF-8 bytes in the returned status.
            c.command("PLACE 2147483647 2147483647 2147483647", "PLACE OK 0 4 0" + c.result(null, "пропуск"));
            state(observer, false);
            step(c, "DROP_B");
            step(c, "USE A");
            c.line(null); // A's previously bound GET must remain usable.
            state(observer, false);
            stage = "P4 SESSIONS RESERVE RETRY";
            try (var p = observer.prepareCall(CALL)) {
                p.registerOutParameter(4, java.sql.Types.NUMERIC);
                p.registerOutParameter(5, java.sql.Types.NUMERIC);
                p.registerOutParameter(6, java.sql.Types.VARCHAR);
                p.setLong(1, 201);
                p.setLong(2, 1);
                p.setLong(3, 3);
                check(!p.execute() && p.getUpdateCount() == -1);
                check(p.getLong(4) == 1 && !p.wasNull());
                check(p.getLong(5) == 4 && !p.wasNull());
                check("резерв".equals(p.getString(6)) && !p.wasNull());
                state(observer, true);
            } finally {
                observer.rollback();
            }
            state(observer, false);
        }
    }

    // A and B share a C environment and manage separate transactions.
    // The JDBC connection has a separate v12 session and its own transaction.
    private static final class TxProfiles {
        private static final String VIEW = "procedure inspect(p_id in number, p_request in number, "
                + "p_held out number, p_need out number)";
        private static final String VIEW_SPEC = "create package altora.reserve_view as " + VIEW + "; end;";
        private static final String VIEW_BODY = """
                create package body altora.reserve_view as
                  @view@ as
                    v_stock number;
                    v_need number;
                  begin
                    select held into p_held from altora.stock_balance where id = p_id;
                    begin
                      select stock_id, need into v_stock, v_need from altora.stock_hold
                        where request_id = p_request;
                      if v_stock = p_id then
                        p_need := v_need;
                      else
                        p_need := null;
                      end if;
                    exception
                      when no_data_found then p_need := null;
                    end;
                  end inspect;
                end reserve_view;
                """.replace("@view@", VIEW);
        private static final String RELEASE_CALL = "begin altora.reserve_api.release_hold(?, ?, ?, ?, ?); end;";

        private record Hold(int request, int need) {}

        private static final List<Hold> EMPTY = List.of();
        private static final List<Hold> FIRST = List.of(new Hold(201, 3));
        private static final List<Hold> BOTH = List.of(new Hold(201, 3), new Hold(202, 2));
        private static final List<Hold> ONLY_301 = List.of(new Hold(301, 2));
        private static final List<Hold> PENDING = List.of(new Hold(301, 2), new Hold(302, 1));

        private static void install(Connection db) throws SQLException {
            stage = "P4 TX SEED";
            Reserve.seedTables(db);
            try (var s = db.createStatement()) {
                stage = "P4 TX INSTALL RESERVE";
                Reserve.ddl(s, StockReleaseServerTest.SPEC);
                Reserve.ddl(s, StockReleaseServerTest.BODY);
                stage = "P4 TX INSTALL VIEW";
                Reserve.ddl(s, VIEW_SPEC);
                Reserve.ddl(s, VIEW_BODY);
            }
            jdbc(db, EMPTY);
        }

        private static int held(List<Hold> expected) {
            return expected.stream().mapToInt(Hold::need).sum();
        }

        // Always open fresh result sets. Check the complete tables, including
        // the zone and any unexpected keys, even when both plans return NULL.
        private static void jdbc(Connection db, List<Hold> expected) throws SQLException {
            stage = "P4 TX JDBC BALANCE";
            try (var s = db.createStatement();
                 var rs = s.executeQuery("select * from altora.stock_balance order by id")) {
                check(rs.next() && "1".equals(rs.getString(1)) && "7".equals(rs.getString(2)));
                check(Integer.toString(held(expected)).equals(rs.getString(3)));
                check("юг".equals(rs.getString(4)) && !rs.next());
            }
            stage = "P4 TX JDBC HOLDS";
            try (var s = db.createStatement();
                 var rs = s.executeQuery("select * from altora.stock_hold order by request_id")) {
                for (var h : expected) {
                    check(rs.next() && Integer.toString(h.request()).equals(rs.getString(1)));
                    check("1".equals(rs.getString(2)) && Integer.toString(h.need()).equals(rs.getString(3)));
                    check("юг".equals(rs.getString(4)));
                }
                check(!rs.next());
            }
        }

        private static void inspect(BindClient c, String side, int first, List<Hold> expected)
                throws Exception {
            step(c, "USE " + side);
            for (int request = first; request <= first + 1; request++) {
                String need = " -1 0 0";
                for (var h : expected) {
                    if (h.request() == request) need = " 0 4 " + h.need();
                }
                c.command("INSPECT 1 " + request, "INSPECT OK 0 4 " + held(expected) + need);
            }
        }

        private static void visible(BindClient c, Connection db, int first, List<Hold> a,
                                    List<Hold> b, List<Hold> observer) throws Exception {
            inspect(c, "A", first, a);
            inspect(c, "B", first, b);
            jdbc(db, observer);
        }

        private static void tx(BindClient c, String side, String command) throws Exception {
            step(c, "USE " + side);
            c.command(command, "TX OK");
        }

        private static void place(BindClient c, String side, int request, int need, long free)
                throws Exception {
            step(c, "USE " + side);
            c.command("PLACE " + request + " 1 " + need, "PLACE OK 0 4 1" + c.result(free, "резерв"));
        }

        private static void release(BindClient c, String side, int request) throws Exception {
            step(c, "USE " + side);
            c.command("RELEASE_HOLD " + request + " 1", "RELEASE_HOLD OK 0 4 1" + c.result(7L, "снято"));
        }

        private static void route(BindClient c, Connection db) throws Exception {
            for (String side : List.of("A", "B")) {
                step(c, "USE " + side);
                step(c, "PREPARE_INSPECT");
                step(c, "RESERVE");
                step(c, "PREPARE_RELEASE");
            }
            visible(c, db, 201, EMPTY, EMPTY, EMPTY);
            // Longest RELEASE_HOLD input and a NULL free count on no match.
            step(c, "USE B");
            c.command("RELEASE_HOLD 2147483647 2147483647", "RELEASE_HOLD OK 0 4 0" + c.result(null, "сверка"));
            visible(c, db, 201, EMPTY, EMPTY, EMPTY);
            place(c, "A", 201, 3, 4);
            visible(c, db, 201, FIRST, EMPTY, EMPTY);
            tx(c, "A", "SAVEPOINT KEEP");
            visible(c, db, 201, FIRST, EMPTY, EMPTY);
            step(c, "USE B");
            c.command("ROLLBACK TO KEEP", "TX REJECTED NO_SAVEPOINT");
            visible(c, db, 201, FIRST, EMPTY, EMPTY);
            tx(c, "B", "SAVEPOINT KEEP");
            visible(c, db, 201, FIRST, EMPTY, EMPTY);
            place(c, "A", 202, 2, 2);
            visible(c, db, 201, BOTH, EMPTY, EMPTY);
            // Failed lookup must preserve the non-NULL outputs of the last
            // inspection and leave A's reservations and savepoint intact.
            step(c, "USE A");
            c.command("INSPECT 2147483647 2147483647", "REJECTED NO_DATA_FOUND");
            visible(c, db, 201, BOTH, EMPTY, EMPTY);
            tx(c, "B", "ROLLBACK TO KEEP");
            visible(c, db, 201, BOTH, EMPTY, EMPTY);
            tx(c, "A", "ROLLBACK TO KEEP");
            visible(c, db, 201, FIRST, EMPTY, EMPTY);
            tx(c, "A", "COMMIT");
            visible(c, db, 201, FIRST, FIRST, FIRST);
            tx(c, "B", "ROLLBACK TO KEEP");
            visible(c, db, 201, FIRST, FIRST, FIRST);
            release(c, "B", 201);
            visible(c, db, 201, FIRST, EMPTY, FIRST);
            tx(c, "B", "ROLLBACK");
            visible(c, db, 201, FIRST, FIRST, FIRST);
            release(c, "B", 201);
            visible(c, db, 201, FIRST, EMPTY, FIRST);
            tx(c, "B", "COMMIT");
            visible(c, db, 201, EMPTY, EMPTY, EMPTY);
        }

        private static void jdbcCall(Connection db, boolean create, int request, int need, int free)
                throws SQLException {
            stage = create ? "P4 TX JDBC PLACE" : "P4 TX JDBC RELEASE";
            try (var p = db.prepareCall(create ? Reserve.CALL : RELEASE_CALL)) {
                int out = create ? 4 : 3;
                p.registerOutParameter(out, java.sql.Types.NUMERIC);
                p.registerOutParameter(out + 1, java.sql.Types.NUMERIC);
                p.registerOutParameter(out + 2, java.sql.Types.VARCHAR);
                p.setLong(1, request);
                p.setLong(2, 1);
                if (create) p.setLong(3, need);
                check(!p.execute() && p.getUpdateCount() == -1);
                check(p.getLong(out) == 1 && !p.wasNull());
                check(p.getLong(out + 1) == free && !p.wasNull());
                check((create ? "резерв" : "снято").equals(p.getString(out + 2)) && !p.wasNull());
            }
        }

        private static void swap(BindClient c, Connection db) throws Exception {
            var fromJdbc = List.of(new Hold(401, 3));
            var fromC = List.of(new Hold(402, 2));
            jdbcCall(db, true, 401, 3, 4);
            visible(c, db, 401, EMPTY, EMPTY, fromJdbc);
            db.commit();
            visible(c, db, 401, fromJdbc, fromJdbc, fromJdbc);
            release(c, "A", 401);
            visible(c, db, 401, EMPTY, fromJdbc, fromJdbc);
            tx(c, "A", "COMMIT");
            visible(c, db, 401, EMPTY, EMPTY, EMPTY);

            place(c, "B", 402, 2, 5);
            visible(c, db, 401, EMPTY, fromC, EMPTY);
            tx(c, "B", "COMMIT");
            visible(c, db, 401, fromC, fromC, fromC);
            jdbcCall(db, false, 402, 0, 7);
            visible(c, db, 401, fromC, fromC, EMPTY);
            db.rollback();
            visible(c, db, 401, fromC, fromC, fromC);
            jdbcCall(db, false, 402, 0, 7);
            visible(c, db, 401, fromC, fromC, EMPTY);
            db.commit();
            visible(c, db, 401, EMPTY, EMPTY, EMPTY);
        }

        private static void lost(BindClient c, Connection db) throws Exception {
            for (String side : List.of("A", "B")) {
                step(c, "USE " + side);
                step(c, "PREPARE_INSPECT");
            }
            // Keep B's inspection plan live across the loss of A.
            visible(c, db, 301, EMPTY, EMPTY, EMPTY);
            step(c, "USE A");
            step(c, "RESERVE");
            place(c, "A", 301, 2, 5);
            visible(c, db, 301, ONLY_301, EMPTY, EMPTY);
            step(c, "USE A");
            c.command("COMMIT_LOST", "TX UNKNOWN");
            // No retry or new login. Resolve the outcome on B and JDBC.
            inspect(c, "B", 301, ONLY_301);
            jdbc(db, ONLY_301);
            // Only now prepare B's place command. An unowned preparation
            // from before the disconnect would have been invalidated.
            step(c, "RESERVE");
            place(c, "B", 302, 1, 4);
            inspect(c, "B", 301, PENDING);
            jdbc(db, ONLY_301);
            step(c, "DROP_B");
            jdbc(db, ONLY_301);
        }

        private static ProcessBuilder serverProcess(String executable, String mode, String db) {
            return new ProcessBuilder(executable, "--port", "0", mode, db, "--allow-package-ddl",
                    "--package-dictionary", "--allow-package-insert", "--allow-package-update",
                    "--allow-package-delete");
        }

        static void run(String server, String definer, String lossDefiner, String prefix) throws Exception {
            for (String profile : List.of("cp1251", "utf16le")) {
                Charset encoding = profile.equals("cp1251") ? Charset.forName("windows-1251") : UTF_16LE;
                String db = prefix + "-tx-" + profile;
                String label = "P4 TX " + profile + " ";
                stage = label + "CREATE";
                ServerTest.serve(serverProcess(server, "--create-typed", db), port -> {
                    try (var observer = connect(port, 12)) {
                        observer.setAutoCommit(false);
                        install(observer);
                        client(definer, port, true, profile, true, io -> {
                            var c = new BindClient(io, encoding);
                            route(c, observer);
                            System.out.println(label + "SAVEPOINT RELEASE OK");
                            swap(c, observer);
                        });
                        jdbc(observer, EMPTY);
                        System.out.println(label + "JDBC SWAP OK");
                        client(lossDefiner, port, true, profile, true,
                                io -> lost(new BindClient(io, encoding), observer));
                        jdbc(observer, ONLY_301);
                    }
                });
                System.out.println(label + "COMMIT UNKNOWN VERIFIED OK");
                stage = label + "OPEN";
                ServerTest.serve(serverProcess(server, "--open-typed", db), port -> {
                    try (var observer = connect(port, 12)) {
                        observer.setAutoCommit(false);
                        jdbc(observer, ONLY_301);
                        client(definer, port, true, profile, true, io -> {
                            var c = new BindClient(io, encoding);
                            for (String side : List.of("A", "B")) {
                                step(c, "USE " + side);
                                step(c, "PREPARE_INSPECT");
                            }
                            visible(c, observer, 301, ONLY_301, ONLY_301, ONLY_301);
                        });
                    }
                });
                System.out.println(label + "REOPEN OK");
            }
        }
    }

    private static void seedScalar(Connection db) throws SQLException {
        stage = "P4 SCALAR SEED";
        try (var s = db.createStatement()) {
            Reserve.ddl(s, "create table altora.stock(id number not null, qty number, "
                    + "held number, zone varchar2(16))");
            for (String row : List.of("1,7,2,'юг'", "2,8,8,'север'", "3,null,0,'юг'",
                    "4294967297,4294967298,2,'юг'")) {
                check(s.executeUpdate("insert into altora.stock values (" + row + ")") == 1);
            }
        }
        db.commit();
    }

    // A missing row and a row containing a NULL quantity are distinct.
    private static Long quantity(Connection db, long key, Long expected, boolean present) throws SQLException {
        stage = "SCALAR JDBC SELECT PREPARE";
        try (var s = db.prepareStatement("select qty from altora.stock where id = ?")) {
            String checkStage = "SCALAR JDBC " + (!present ? "ABSENT"
                    : expected == null ? "NULL RESULT" : "NUMBER");
            stage = checkStage + " BIND";
            s.setLong(1, key);
            stage = checkStage + " EXECUTE";
            try (var rows = s.executeQuery()) {
                stage = checkStage + " FETCH";
                check(rows.next() == present);
                if (!present) return null;
                long n = rows.getLong(1);
                stage = checkStage + " COMPARE";
                Long result = rows.wasNull() ? null : n;
                check(Objects.equals(result, expected) && !rows.next());
                return result;
            }
        }
    }

    private static void selectInto(Connection db, BindClient c) throws Exception {
        String block = "begin select qty into :p1 from altora.stock where id = :p2; end;";
        for (String side : List.of("A", "B")) {
            step(c, "USE " + side);
            c.prepareScalar(block);
        }
        step(c, "USE A");
        c.scalar(1L, quantity(db, 1L, 7L, true), 4);
        c.scalar(3L, quantity(db, 3L, null, true), 4);
        step(c, "USE B");
        long big = 4294967297L;
        Long qty = quantity(db, big, 4294967298L, true);
        c.command("SCALAR_EXEC " + big, "REJECTED OUT_CAPACITY");
        c.widenScalar();
        c.scalar(big, qty, 8);
        c.scalar(3L, quantity(db, 3L, null, true), 8);
        quantity(db, 55L, null, false);
        c.command("SCALAR_EXEC 55", "REJECTED NO_DATA_FOUND");
        c.scalar(2L, quantity(db, 2L, 8L, true), 8);
        // NULL in an ordinary numeric predicate has its own rejection
        // in both SELECT and SELECT INTO (server/core/dbms-output.md).
        stage = "SCALAR JDBC NULL INPUT";
        try (var s = db.prepareStatement("select qty from altora.stock where id = ?")) {
            s.setNull(1, java.sql.Types.NUMERIC);
            try {
                s.executeQuery().close();
                throw new AssertionError();
            } catch (V6Session.ServerError error) {
                check("TYPE_MISMATCH".equals(error.code()));
            }
            c.command("SCALAR_EXEC NULL", "REJECTED TYPE_MISMATCH");
            stage = "SCALAR JDBC REUSE";
            s.setLong(1, big);
            try (var rows = s.executeQuery()) {
                check(rows.next() && rows.getLong(1) == qty && !rows.wasNull() && !rows.next());
            }
            c.scalar(big, qty, 8);
        }

        stage = "P4 SCALAR JDBC UPDATE";
        try (var s = db.createStatement()) {
            check(s.executeUpdate("update altora.stock set qty = 0 where id = 1") == 1);
        }
        quantity(db, 1L, 0L, true); // the writer sees its own update
        c.scalar(1L, 7L, 8);
        step(c, "USE A");
        c.scalar(1L, 7L, 4);
        db.commit();
        Long zero = quantity(db, 1L, 0L, true);
        c.scalar(1L, zero, 4);
        step(c, "USE B");
        c.scalar(1L, zero, 8);

        stage = "P4 SCALAR JDBC BOUNDARIES";
        try (var s = db.prepareStatement("insert into altora.stock values (?, ?, 0, 'юг')")) {
            for (long key : new long[]{Long.MIN_VALUE, Long.MAX_VALUE}) {
                s.setLong(1, key);
                s.setLong(2, key);
                check(s.executeUpdate() == 1);
            }
        }
        db.commit();
        for (long key : new long[]{Long.MIN_VALUE, Long.MAX_VALUE})
            c.scalar(key, quantity(db, key, key, true), 8);
        step(c, "RELEASE_SCALAR");
        step(c, "USE A");
        c.scalar(2L, quantity(db, 2L, 8L, true), 4);
        step(c, "RELEASE_SCALAR");
    }

    private static void scalarProfiles(String server, String definer) throws Exception {
        for (String profile : List.of("cp1251", "utf16le")) {
            stage = "P4 SCALAR CREATE " + profile;
            Charset encoding = profile.equals("cp1251") ? Charset.forName("windows-1251") : UTF_16LE;
            ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory",
                    "--allow-package-ddl", "--package-dictionary"), port -> {
                try (var db = connect(port, 12)) {
                    db.setAutoCommit(false);
                    seedScalar(db);
                    client(definer, port, true, profile, true,
                            io -> selectInto(db, new BindClient(io, encoding)));
                }
            });
            System.out.println("P4 SCALAR " + profile + " SELECT INTO INT64 OK");
        }
    }

    private static void sessionProcess(int port, String definer, String profile,
                                       boolean reopen, boolean reserve) throws Exception {
        Charset encoding = profile.equals("cp1251") ? Charset.forName("windows-1251") : UTF_16LE;
        try (var observer = connect(port, 12)) {
            observer.setAutoCommit(false);
            if (reserve) Reserve.seed(observer);
            client(definer, port, true, profile, true, io -> {
                var c = new BindClient(io, encoding);
                if (!reserve && !reopen) savepoints(c);
                if (reserve) Reserve.run(observer, c);
                else twoOwners(observer, c, reopen);
            });
        }
    }

    private static void sessionProfiles(String server, String definer, String prefix) throws Exception {
        for (String profile : List.of("cp1251", "utf16le")) {
            String db = prefix + "-" + profile;
            stage = "P4 SESSIONS CREATE " + profile;
            ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db,
                    "--allow-package-ddl", "--package-dictionary"), port -> {
                seed(port);
                sessionProcess(port, definer, profile, false, false);
            });
            System.out.println("P4 SESSIONS " + profile + " UNKNOWN_NAME 9 14 STALE_PACKAGE OWNER OK");
            stage = "P4 SESSIONS OPEN " + profile;
            ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--open-typed", db,
                    "--allow-package-ddl", "--package-dictionary"),
                    port -> sessionProcess(port, definer, profile, true, false));
            System.out.println("P4 SESSIONS " + profile + " REOPEN OK");
            stage = "P4 SESSIONS RESERVE " + profile;
            ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db + "-reserve",
                    "--allow-package-ddl", "--package-dictionary", "--allow-package-insert",
                    "--allow-package-update"), port -> sessionProcess(port, definer, profile, false, true));
            System.out.println("P4 SESSIONS " + profile + " RESERVE ROLLBACK OK");
        }
    }

    @FunctionalInterface
    private interface Scenario {
        void run(Client client) throws Exception;
    }

    @FunctionalInterface
    private interface BindScenario {
        void run(BindClient a, BindClient b) throws Exception;
    }

    private static void bindings(String executable, int port, BindScenario scenario) throws Exception {
        client(executable, port, true, "cp1251", a ->
                client(executable, port, true, "utf16le", b ->
                        scenario.run(new BindClient(a, Charset.forName("windows-1251")),
                                     new BindClient(b, UTF_16LE))));
    }

    private static void client(String executable, int port, boolean enabled, Scenario scenario)
            throws Exception {
        client(executable, port, enabled, null, scenario);
    }

    private static void client(String executable, int port, boolean enabled, String profile,
                               Scenario scenario) throws Exception {
        client(executable, port, enabled, profile, false, scenario);
    }

    private static void client(String executable, int port, boolean enabled, String profile,
                               boolean sessions, Scenario scenario) throws Exception {
        stage = enabled ? "H ENABLED" : "H DISABLED";
        var command = new ProcessBuilder(executable, Integer.toString(port));
        if (profile != null) command.command().add(profile);
        if (sessions) command.command().add("sessions");
        Process process = command.redirectError(ProcessBuilder.Redirect.DISCARD).start();
        try {
            var replies = new BufferedReader(new InputStreamReader(process.getInputStream(), US_ASCII));
            var client = new Client(process, replies);
            String hello = enabled ? "H OK" : "H BAD_VERSION";
            client.expect(hello);
            System.out.println(hello);
            if (enabled) {
                scenario.run(client);
                if (profile != null) {
                    stage = "C BIND CLOSE " + profile;
                    client.command("CLOSE", "CLOSE OK");
                }
                stage = "EOF";
                process.getOutputStream().close();
            }
            check(process.waitFor(10, TimeUnit.SECONDS));
            check(process.exitValue() == (enabled ? 0 : 1));
            check(replies.readLine() == null);
        } finally {
            if (process.isAlive()) process.destroyForcibly().waitFor();
        }
    }

    private static void run(String server, String publisher, String caller, String dictionary,
                            String binder, String definer, String db) throws Exception {
        stage = "DISABLED";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory"),
                port -> client(publisher, port, false, null));
        stage = "LEGACY";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory",
                "--allow-package-ddl"), port ->
                client(dictionary, port, true, catalog -> legacy(port, catalog)));
        stage = "CREATE";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db,
                "--allow-package-ddl", "--package-dictionary"), port -> {
            client(dictionary, port, true, catalog ->
                    client(publisher, port, true, writer ->
                            client(caller, port, true, reader ->
                                    publish(port, writer, reader, catalog))));
        });
        stage = "OPEN INVALID";
        var open = new ProcessBuilder(server, "--port", "0", "--open-typed", db,
                "--allow-package-ddl", "--package-dictionary");
        ServerTest.serve(open, port -> {
            client(dictionary, port, true, catalog ->
                    client(publisher, port, true, writer ->
                            client(caller, port, true, reader ->
                                    bindings(binder, port, (a, b) ->
                                            bindings(definer, port, (n, w) -> repair(port, caller,
                                                    writer, reader, catalog, a, b, List.of(n, w)))))));
            client(caller, port, true, PortablePackageTest::limit);
            client(caller, port, true, PortablePackageTest::emptyLine);
            client(caller, port, true, reader -> fresh(port, reader, "P4 RECONNECT"));
        });
        stage = "BOUNDARY";
        ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--create-typed", db + "-boundary",
                "--allow-package-ddl", "--package-dictionary"), port ->
                client(dictionary, port, true, catalog ->
                        client(publisher, port, true, writer -> boundary(port, writer, catalog, definer))));
        stage = "OPEN REPLACED";
        ServerTest.serve(open, port -> {
            client(dictionary, port, true, reader -> {
                try (var observer = connect(port, 12)) {
                    observer.setAutoCommit(false);
                    catalog(observer, reader, "REOPEN REPLACED", true, SPEC, CHANGED);
                }
            });
            client(caller, port, true, reader -> fresh(port, reader, "JDBC REOPEN"));
            bindings(binder, port, (a, b) -> reopenedBindings(port, a, b));
            bindings(definer, port, (a, b) -> {
                try (var observer = connect(port, 12)) {
                    observer.setAutoCommit(false);
                    for (var client : List.of(a, b)) {
                        new DefineCursor(observer, client, "BODY").source(CHANGED, true);
                        defineCall(observer, client, 1L);
                    }
                }
            });
            System.out.println("P4 DEFINE REOPEN OK");
        });
    }

    // A separate in-memory server for each encoding. The package source
    // and JDBC call are shared with the server-side integration test.
    private static final class WarehouseProfiles {
        private static final String BLOCK = "begin :p1 := altora.warehouse.free_qty(:p2); end;";
        private static final String EMITTING = WarehouseFunctionServerTest.BODY.replace(
                "    return q - h;", "    dbms_output.put_line('склад');\n    return q - h;");
        private static final long LARGE_ID = 4294967297L;
        private static final long LARGE_FREE = 4294967296L;

        private static void source(Connection db, BindClient c, String command, String expected)
                throws Exception {
            new DefineCursor(db, c, command).source("WAREHOUSE", expected, true);
        }

        private static void arguments(Connection db, BindClient c) throws Exception {
            // The C dictionary subset filters by PACKAGE_NAME. Keep the order
            // within each member without assuming a tie-break for POSITION 1.
            var rows = new DefineCursor(db, c, "ARGUMENTS", "WAREHOUSE").read(true);
            check(rows.size() == 4);
            check(rows.stream().filter(r -> "FREE_QTY".equals(r.get(2))).toList().equals(List.of(
                    row("ALTORA", "WAREHOUSE", "FREE_QTY", "RETURN", "0", "OUT", "NUMBER", null),
                    row("ALTORA", "WAREHOUSE", "FREE_QTY", "P_ID", "1", "IN", "NUMBER", null))));
            check(rows.stream().filter(r -> "READ_QTY".equals(r.get(2))).toList().equals(List.of(
                    row("ALTORA", "WAREHOUSE", "READ_QTY", "P_ID", "1", "IN", "NUMBER", null),
                    row("ALTORA", "WAREHOUSE", "READ_QTY", "P_QTY", "2", "OUT", "NUMBER", null))));
        }

        private static void publish(Connection db, BindClient c) throws Exception {
            step(c, "USE A");
            stage = "P4 WAREHOUSE SPEC";
            c.sql(WarehouseFunctionServerTest.SPEC, "SPECIFICATION VALID");
            stage = "P4 WAREHOUSE INVALID";
            c.sql(WarehouseFunctionServerTest.BAD, "BODY INVALID UNKNOWN_NAME 11 17");
            step(c, "USE B");
            source(db, c, "SPEC", WarehouseFunctionServerTest.SPEC);
            source(db, c, "BODY", WarehouseFunctionServerTest.BAD);
            var errors = new DefineCursor(db, c, "ERRORS").read(true);
            check(errors.equals(List.of(
                    row("ALTORA", "WAREHOUSE", "PACKAGE BODY", "11", "17", "UNKNOWN_NAME"))));
            int line = Integer.parseInt(errors.get(0).get(3));
            int column = Integer.parseInt(errors.get(0).get(4));
            String target = WarehouseFunctionServerTest.BAD.lines().skip(line - 1).findFirst().orElseThrow();
            check(target.startsWith("held_typo ", target.offsetByCodePoints(0, column - 1)));
            // Inspect the publication from C before recompiling via JDBC.
            stage = "P4 WAREHOUSE JDBC WARNING";
            try (var s = db.createStatement()) {
                check(!s.execute("alter package altora.warehouse compile body") && s.getUpdateCount() == 0);
                var warning = s.getWarnings();
                check(warning != null && warning.getNextWarning() == null && "01000".equals(warning.getSQLState()));
                check("PACKAGE BODY INVALID UNKNOWN_NAME (строка 11, столбец 17)".equals(warning.getMessage()));
            }
            step(c, "USE A");
            stage = "P4 WAREHOUSE REPAIR";
            c.sql(WarehouseFunctionServerTest.BODY, "BODY VALID");
            step(c, "USE B");
            source(db, c, "BODY", WarehouseFunctionServerTest.BODY);
            check(new DefineCursor(db, c, "ERRORS").read(true).isEmpty());
            arguments(db, c);
        }

        private static void compare(CallableStatement call, BindClient c, Long id, int width, Long expected)
                throws Exception {
            stage = "P4 WAREHOUSE JDBC VALUE";
            if (id == null) call.setNull(2, java.sql.Types.NUMERIC);
            else call.setLong(2, id);
            check(!call.execute());
            long value = call.getLong(1);
            boolean missing = call.wasNull();
            check(missing == (expected == null) && value == (expected == null ? 0L : expected));
            c.scalar(id, missing ? null : value, width);
        }

        private static void failed(CallableStatement call, long id, String code) throws SQLException {
            stage = "P4 WAREHOUSE JDBC " + code;
            call.setLong(2, id);
            try {
                call.execute();
                throw new AssertionError();
            } catch (V6Session.ServerError e) {
                if (!code.equals(e.code())) throw e;
            }
            try {
                call.getLong(1);
                throw new AssertionError();
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
            try {
                call.wasNull();
                throw new AssertionError();
            } catch (SQLException e) {
                if (!"HY010".equals(e.getSQLState())) throw e;
            }
        }

        private static void duplicates(Connection db, CallableStatement call, BindClient c) throws Exception {
            stage = "P4 WAREHOUSE DUPLICATES";
            try (var s = db.createStatement()) {
                check(s.executeUpdate("insert into altora.stock values (55,9,2,'юг')") == 1);
                check(s.executeUpdate("insert into altora.stock values (55,5,1,'север')") == 1);
                db.commit();
                failed(call, 55, "TOO_MANY_ROWS");
                c.command("SCALAR_EXEC 55", "REJECTED TOO_MANY_ROWS");
                check(s.executeUpdate("delete from altora.stock where id=55") == 2);
                db.commit();
            }
            // Neither caller prepares again after the cardinality error.
            compare(call, c, 55L, 8, null);
            compare(call, c, 1L, 8, 5L);
        }

        private static void exercise(Connection db, BindClient c) throws Exception {
            publish(db, c);
            enableBoth(c);
            try (var call = db.prepareCall(WarehouseFunctionServerTest.CALL)) {
                call.registerOutParameter(1, java.sql.Types.NUMERIC);
                step(c, "USE A");
                c.prepareScalar(BLOCK);
                compare(call, c, 1L, 4, 5L);
                step(c, "USE B");
                c.prepareScalar(BLOCK);
                compare(call, c, 2L, 4, 0L);
                c.command("SCALAR_EXEC " + LARGE_ID, "REJECTED OUT_CAPACITY");
                c.widenScalar();
                compare(call, c, LARGE_ID, 8, LARGE_FREE);
                compare(call, c, 2L, 8, 0L);
                compare(call, c, 3L, 8, null);
                compare(call, c, null, 8, null);
                compare(call, c, 1L, 8, 5L);
                duplicates(db, call, c);

                // Keep the selected A plan alive. Prepare and bind a new
                // command on the B side without choosing an owner yet.
                step(c, "RELEASE_SCALAR");
                c.line(null);
                step(c, "USE A");
                compare(call, c, 1L, 4, 5L);
                c.line(null);
                step(c, "USE B");
                c.prepareScalar(BLOCK);
                c.widenScalar();
                stage = "P4 WAREHOUSE REPLACE";
                check(!EMITTING.equals(WarehouseFunctionServerTest.BODY));
                c.sql(EMITTING, "BODY VALID");
                c.line(null);
                failed(call, 1, "STALE_PACKAGE");
                step(c, "USE A");
                c.command("SCALAR_EXEC 1", "REJECTED STALE_PACKAGE");
                c.line(null);
                step(c, "RELEASE_SCALAR");
            }

            try (var fresh = db.prepareCall(WarehouseFunctionServerTest.CALL)) {
                fresh.registerOutParameter(1, java.sql.Types.NUMERIC);
                // The first final P on B must preserve the eight-byte registration.
                step(c, "USE B");
                compare(fresh, c, LARGE_ID, 8, LARGE_FREE);
                c.line("склад");
                c.line(null);
                step(c, "RELEASE_SCALAR");
                step(c, "USE A");
                c.line(null);
                c.prepareScalar(BLOCK);
                compare(fresh, c, 1L, 4, 5L);
                c.line("склад");
                c.line(null);
                step(c, "RELEASE_SCALAR");
                step(c, "USE B");
                c.line(null);
                source(db, c, "BODY", EMITTING);
                check(new DefineCursor(db, c, "ERRORS").read(true).isEmpty());
                arguments(db, c);
            }
        }

        static void run(String server, String definer) throws Exception {
            for (String profile : List.of("cp1251", "utf16le")) {
                Charset encoding = profile.equals("cp1251") ? Charset.forName("windows-1251") : UTF_16LE;
                stage = "P4 WAREHOUSE " + profile + " START";
                ServerTest.serve(new ProcessBuilder(server, "--port", "0", "--typed-memory",
                        "--allow-package-ddl", "--package-dictionary"), port -> {
                    try (var db = connect(port, 12)) {
                        db.setAutoCommit(false);
                        seedScalar(db);
                        client(definer, port, true, profile, true, io ->
                                exercise(db, new BindClient(io, encoding)));
                    }
                });
                System.out.println("P4 WAREHOUSE " + profile + " INT64 STALE_PACKAGE OUTPUT OK");
            }
        }
    }

    public static void main(String[] args) {
        try {
            if (args.length == 3 && args[0].equals("--scalar")) {
                scalarProfiles(args[1], args[2]);
                return;
            }
            if (args.length == 3 && args[0].equals("--function")) {
                WarehouseProfiles.run(args[1], args[2]);
                return;
            }
            check(args.length >= 8 && args.length <= 10);
            run(args[0], args[1], args[2], args[3], args[4], args[5],
                    Path.of(args[6]).toAbsolutePath().toString());
            api(args[0], args[5], Path.of(args[7]).toAbsolutePath().toString());
            if (args.length >= 9) {
                String prefix = Path.of(args[8]).toAbsolutePath().toString();
                sessionProfiles(args[0], args[5], prefix);
                if (args.length == 10) TxProfiles.run(args[0], args[5], args[9], prefix);
            }
            System.out.println("PASS P4");
        } catch (Exception | AssertionError failure) {
            // Keep SQL, result cells, paths and session details out of reports.
            System.err.println("FAIL P4 " + stage);
            System.exit(1);
        }
    }
}
