package org.altoradb.jdbc;

import java.io.DataInputStream;
import java.math.BigInteger;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.channels.ServerSocketChannel;
import java.nio.charset.StandardCharsets;
import java.sql.DriverManager;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.SQLNonTransientConnectionException;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

/** Подставной сервер с независимым формированием кадров. */
public final class PeerTest {
    private static final int TIMEOUT = 5000;

    @FunctionalInterface
    interface Step<T> {
        void run(T arg) throws Exception;
    }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта протокола");
    }

    private static void test(Step<Socket> peer, Step<Integer> client) throws Exception {
        test(6, peer, client);
    }

    static void test(int version, Step<Socket> peer, Step<Integer> client) throws Exception {
        test(version, null, peer, client);
    }

    static void test(int version, Integer extensions, Step<Socket> peer, Step<Integer> client) throws Exception {
        try (var channel = ServerSocketChannel.open()) {
            var listener = channel.socket();
            listener.bind(new InetSocketAddress("127.0.0.1", 0), 1);
            listener.setSoTimeout(TIMEOUT);
            FutureTask<Void> server = new FutureTask<>(() -> {
                try (Socket socket = listener.accept()) {
                    socket.setSoTimeout(TIMEOUT);
                    socket.setTcpNoDelay(true);
                    ByteBuffer data = read(socket, 'H', 0);
                    check(data.get() == version);
                    if (version == 11) check(data.getInt() == (extensions == null ? 0x200 : extensions));
                    check(!data.hasRemaining());
                    peer.run(socket);
                }
                return null;
            });
            new Thread(server).start();
            client.run(listener.getLocalPort());
            server.get(TIMEOUT, TimeUnit.MILLISECONDS);
            // Включая отказ H, повторного соединения с другой версией не должно быть.
            channel.configureBlocking(false);
            try (var extra = channel.accept()) {
                check(extra == null);
            }
        }
    }

    static ByteBuffer buffer() {
        return ByteBuffer.allocate(128).order(ByteOrder.LITTLE_ENDIAN);
    }

    private static ByteBuffer hello() {
        return buffer().put((byte) 0).put((byte) 6).putInt(31).putLong(9)
                .putShort((short) 65535).put(new byte[16]);
    }

    static ByteBuffer ok(long request) {
        return buffer().put((byte) 0).putLong(request);
    }

    static ByteBuffer read(Socket socket, char op, long request) throws Exception {
        DataInputStream in = new DataInputStream(socket.getInputStream());
        int size = Integer.reverseBytes(in.readInt());
        check(size > 0 && size <= 1048576);
        ByteBuffer frame = ByteBuffer.wrap(in.readNBytes(size)).order(ByteOrder.LITTLE_ENDIAN);
        check(frame.limit() == size && frame.get() == op);
        if (request != 0) check(frame.getLong() == request);
        return frame;
    }

    static void send(Socket socket, ByteBuffer body) throws Exception {
        var out = socket.getOutputStream();
        out.write(buffer().putInt(body.position()).array(), 0, 4);
        out.write(body.array(), 0, body.position());
    }

    private static void broken(Step<Socket> peer, Step<V6Session> request) throws Exception {
        test(socket -> {
            send(socket, hello());
            peer.run(socket);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (V6Session session = new V6Session(port, TIMEOUT)) {
                try {
                    request.run(session);
                    throw new AssertionError("Принят повреждённый ответ");
                } catch (SQLNonTransientConnectionException expected) {
                    check(session.isClosed() && "08006".equals(expected.getSQLState()));
                }
            }
        });
    }

    private static void frames() throws Exception {
        for (var bad : List.of(hello().put(1, (byte) 5), hello().putInt(2, 63),
                hello().putLong(6, 0), hello().putShort(14, (short) 0),
                hello().position(31), hello().put((byte) 0))) {
            test(socket -> {
                send(socket, bad);
                check(socket.getInputStream().read() == -1);
            }, port -> {
                try (var session = new V6Session(port, TIMEOUT)) {
                    check(session.isClosed());
                } catch (SQLNonTransientConnectionException expected) {
                    check("08001".equals(expected.getSQLState()));
                }
            });
        }
        for (var bad : List.of(ok(2), ok(0), ok(1).put((byte) 7), ok(1).put(0, (byte) 2),
                ok(1).put(0, (byte) 1), ok(1).put(0, (byte) 1).put((byte) 'a'),
                ok(2).put(0, (byte) 1).put((byte) 'E'), ok(1).position(8))) {
            broken(socket -> {
                read(socket, 'D', 1);
                send(socket, bad);
            }, session -> session.ddl("ddl"));
        }
        for (int length : new int[]{0, -1, 1048577}) {
            broken(socket -> {
                read(socket, 'T', 1);
                socket.getOutputStream().write(buffer().putInt(length).array(), 0, 4);
            }, session -> session.transaction("commit"));
        }
        // Обрыв заголовка либо тела после запроса записи. Любая повторная запись
        // в сокет видна в broken вместо ожидаемого EOF.
        for (int length : new int[]{0, 2, 8}) {
            broken(socket -> {
                read(socket, 'T', 1);
                socket.getOutputStream().write(buffer().putInt(9).putLong(0).array(), 0, length);
                socket.shutdownOutput();
            }, session -> session.transaction("commit"));
        }
    }

    private static ByteBuffer select() {
        return ok(1).putLong(1).put((byte) 1).putInt(1).put((byte) 1)
                .put((byte) 'A').putInt(0).putInt(2);
    }

    private static void results() throws Exception {
        var invalidBind = ok(1).putLong(1).put((byte) 3).putInt(0).putInt(1)
                .put((byte) 3).put((byte) 'A').put((byte) '$').put((byte) 'B');
        for (var bad : List.of(invalidBind, select().put(23, (byte) '$'),
                select().putLong(9, 0), select().put(17, (byte) 0),
                select().putInt(18, 33), select().put(23, (byte) 'a'),
                select().putInt(28, 4001), select().put((byte) 0))) {
            broken(socket -> {
                read(socket, 'P', 1);
                send(socket, bad);
            }, session -> session.prepare("select"));
        }
        for (var bad : List.of(ok(2).put((byte) 1).putLong(0), ok(2).put((byte) 2).putLong(1),
                ok(2).put((byte) 3).putInt(0))) {
            broken(socket -> {
                read(socket, 'P', 1);
                send(socket, select());
                read(socket, 'E', 2);
                send(socket, bad);
            }, session -> session.execute(session.prepare("select"), List.of()));
        }
        for (var bad : List.of(ok(3).putInt(2), ok(3).putInt(-1), ok(3).putInt(1),
                ok(3).putInt(1).put((byte) 1).putLong(5), ok(3).putInt(1).put((byte) 9),
                ok(3).putInt(1).put((byte) 2).putInt(3).put(new byte[3]),
                ok(3).putInt(1).put((byte) 2).putInt(1).put((byte) 0xff),
                ok(3).putInt(1).put((byte) 2).putInt(1).put((byte) 0),
                ok(3).putInt(1).put((byte) 0).put((byte) 0))) {
            broken(socket -> {
                read(socket, 'P', 1);
                send(socket, select());
                read(socket, 'E', 2);
                send(socket, ok(2).put((byte) 1).putLong(7));
                read(socket, 'F', 3);
                send(socket, bad);
            }, session -> {
                var cursor = (V6Session.Cursor) session.execute(session.prepare("select"), List.of());
                session.fetch(cursor, 1);
            });
        }
    }

    private static void values() throws Exception {
        String limit = "ё".repeat(2000);
        test(socket -> {
            send(socket, hello());
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 3).putInt(0).putInt(1)
                    .put((byte) 1).put((byte) 'V'));
            ByteBuffer body = read(socket, 'E', 2);
            check(body.getLong() == 1 && body.getInt() == 1 && body.get() == 1);
            check(body.getLong() == Long.MIN_VALUE && !body.hasRemaining());
            send(socket, ok(2).put((byte) 2).putLong(-1));
            var text = read(socket, 'E', 3);
            check(text.getLong() == 1 && text.getInt() == 1 && text.get() == 2);
            check(text.getInt() == 4000 && text.equals(StandardCharsets.UTF_8.encode(limit)));
            send(socket, ok(3).put((byte) 2).putLong(1));
            read(socket, 'C', 4);
            send(socket, ok(4));
        }, port -> {
            V6Session session = new V6Session(port, TIMEOUT);
            try (session) {
                var plan = session.prepare("update");
                for (String invalid : List.of(limit + "a", "ё".repeat(2001), "\ud800", "a\0b")) {
                    try {
                        session.execute(plan, List.of(invalid));
                        throw new AssertionError("Принята недопустимая строка");
                    } catch (SQLDataException expected) {
                        check(!session.isClosed());
                    }
                }
                var result = (V6Session.Count) session.execute(plan, List.of(Long.MIN_VALUE));
                check(result.rows().equals(BigInteger.ONE.shiftLeft(64).subtract(BigInteger.ONE)));
                check(session.execute(plan, List.of(limit)).equals(new V6Session.Count(BigInteger.ONE)));
            }
            session.close();
        });
    }

    // Сервер может вернуть значение u64, выходящее за диапазон JDBC.
    // Каждому выполнению соответствует ровно одна фиксация, без повтора E.
    private static void jdbcCounts() throws Exception {
        test(socket -> {
            send(socket, hello());
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 3).putInt(0).putInt(0));
            long request = 2;
            for (long count : new long[]{1L << 32, -1L}) {
                read(socket, 'E', request);
                send(socket, ok(request++).put((byte) 2).putLong(count));
                read(socket, 'T', request);
                send(socket, ok(request++));
            }
            read(socket, 'R', request);
            send(socket, ok(request++));
            read(socket, 'C', request);
            send(socket, ok(request));
        }, port -> {
            try (var connection = java.sql.DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port);
                 var statement = connection.prepareStatement("update app.t set grp=3 where id=1")) {
                try {
                    statement.executeUpdate();
                    throw new AssertionError("Усечение счётчика до int");
                } catch (SQLDataException expected) {
                    check(statement.getLargeUpdateCount() == (1L << 32));
                }
                try {
                    statement.executeLargeUpdate();
                    throw new AssertionError("Усечение счётчика до long");
                } catch (SQLDataException expected) {
                    check("22003".equals(expected.getSQLState()));
                }
            }
        });
    }

    static ByteBuffer error(long request, String code) {
        return ok(request).put(0, (byte) 1).put(code.getBytes(StandardCharsets.US_ASCII));
    }

    static void transaction(Socket socket, long request, String command) throws Exception {
        check(StandardCharsets.US_ASCII.decode(read(socket, 'T', request)).toString().equalsIgnoreCase(command));
    }

    private enum Failure { COMMIT, ROLLBACK, LOST_COMMIT, LOST_ROLLBACK }

    private static void jdbcCommitFailure(Failure failure) throws Exception {
        test(socket -> {
            send(socket, hello());
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 2).putInt(0).putInt(0));
            read(socket, 'E', 2);
            send(socket, ok(2).put((byte) 2).putLong(1));
            transaction(socket, 3, "COMMIT");
            if (failure != Failure.LOST_COMMIT) {
                send(socket, error(3, "DUPLICATE_KEY"));
                // До следующего E обязателен откат отказавшей транзакции.
                transaction(socket, 4, "ROLLBACK");
                if (failure == Failure.COMMIT) {
                    send(socket, ok(4));
                    read(socket, 'E', 5);
                    send(socket, ok(5).put((byte) 2).putLong(1));
                    transaction(socket, 6, "COMMIT");
                    send(socket, ok(6));
                    read(socket, 'R', 7);
                    send(socket, ok(7));
                    read(socket, 'C', 8);
                    send(socket, ok(8));
                    return;
                }
                if (failure == Failure.ROLLBACK) {
                    send(socket, error(4, "RECOVERY_REQUIRED"));
                    read(socket, 'C', 5);
                    send(socket, ok(5));
                    return;
                }
            }
            socket.shutdownOutput();
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var c = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port);
                 var stmt = c.prepareStatement("insert into app.t values(1)")) {
                try {
                    stmt.executeUpdate();
                    throw new AssertionError("Не получена ошибка автофиксации");
                } catch (V6Session.ServerError e) {
                    check(e.code().equals("DUPLICATE_KEY") && failure != Failure.LOST_COMMIT);
                    if (failure == Failure.COMMIT) {
                        check(e.getSuppressed().length == 0 && c.getAutoCommit() && stmt.getUpdateCount() == -1);
                        check(stmt.executeUpdate() == 1);
                        return;
                    }
                    check(e.getSuppressed().length == 1);
                    Throwable cause = e.getSuppressed()[0];
                    if (failure == Failure.ROLLBACK) {
                        check(cause instanceof V6Session.ServerError err && err.code().equals("RECOVERY_REQUIRED"));
                    } else {
                        check(cause instanceof SQLNonTransientConnectionException);
                    }
                } catch (SQLNonTransientConnectionException e) {
                    check(failure == Failure.LOST_COMMIT && e.getSQLState().equals("08006"));
                }
                check(c.isClosed() && stmt.isClosed());
            }
        });
    }

    private static void dictionaryFailure() throws Exception {
        test(socket -> {
            send(socket, hello());
            read(socket, 'P', 1);
            send(socket, select());
            read(socket, 'E', 2);
            send(socket, ok(2).put((byte) 1).putLong(7));
            read(socket, 'F', 3);
            send(socket, error(3, "CANCELLED"));
            read(socket, 'X', 4);
            send(socket, ok(4));
            read(socket, 'R', 5);
            send(socket, ok(5));
            read(socket, 'C', 6);
            send(socket, ok(6));
        }, port -> {
            try (var c = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port)) {
                try {
                    c.getMetaData().getSchemas();
                    throw new AssertionError("Потеряна ошибка выборки словаря");
                } catch (V6Session.ServerError e) {
                    check("CANCELLED".equals(e.code()) && !c.isClosed());
                }
            }
        });
    }

    private static void jdbcDdlFailure() throws Exception {
        test(socket -> {
            send(socket, hello());
            transaction(socket, 1, "SAVEPOINT A");
            send(socket, ok(1));
            read(socket, 'D', 2);
            send(socket, error(2, "ID_EXHAUSTED"));
            transaction(socket, 3, "ROLLBACK TO A");
            send(socket, ok(3));
            read(socket, 'D', 4);
            send(socket, error(4, "ID_EXHAUSTED"));
            transaction(socket, 5, "SAVEPOINT B");
            send(socket, ok(5));
            transaction(socket, 6, "ROLLBACK TO A");
            send(socket, error(6, "NO_SAVEPOINT"));
            transaction(socket, 7, "ROLLBACK TO B");
            send(socket, ok(7));
            read(socket, 'C', 8);
            send(socket, ok(8));
        }, port -> {
            try (var c = DriverManager.getConnection("jdbc:altoradb://127.0.0.1:" + port);
                 var ddl = c.prepareStatement("drop table app.t")) {
                c.setAutoCommit(false);
                var a = c.setSavepoint("a");
                for (int i = 0; i < 2; i++) {
                    try {
                        ddl.execute();
                        throw new AssertionError("Ожидался отказ DDL");
                    } catch (V6Session.ServerError e) {
                        check(e.code().equals("ID_EXHAUSTED"));
                    }
                    // Один код отказа возможен до и после неявной фиксации.
                    if (i == 0) c.rollback(a);
                }
                var b = c.setSavepoint("b");
                try {
                    c.rollback(a);
                    throw new AssertionError("Ожидалась потеря точки");
                } catch (V6Session.ServerError e) {
                    check(e.code().equals("NO_SAVEPOINT"));
                }
                try {
                    c.rollback(a);
                    throw new AssertionError("Повторный откат к потерянной точке");
                } catch (SQLException e) {
                    check("3B001".equals(e.getSQLState()));
                }
                c.rollback(b);
            }
        });
    }

    private static void cancellation() throws Exception {
        var received = new CountDownLatch(1);
        try (ServerSocket control = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
            control.setSoTimeout(TIMEOUT);
            test(socket -> {
                send(socket, hello().putShort(14, (short) control.getLocalPort()));
                read(socket, 'P', 1);
                send(socket, select());
                read(socket, 'E', 2);
                received.countDown();
                // Ошибочный ответ на K не закрывает основной канал.
                for (long response : new long[]{3, 2}) {
                    try (Socket signal = control.accept()) {
                        signal.setSoTimeout(TIMEOUT);
                        ByteBuffer data = read(signal, 'K', 2);
                        check(data.getLong() == 9 && data.remaining() == 16);
                        send(signal, ok(response));
                    }
                }
                // Исполнитель уже миновал последнюю точку отмены.
                send(socket, ok(2).put((byte) 1).putLong(7));
                read(socket, 'C', 3);
                send(socket, ok(3));
            }, port -> {
                try (var session = new V6Session(port, TIMEOUT)) {
                    var plan = session.prepare("select");
                    check(!session.cancel(plan));
                    var result = new FutureTask<>(() -> session.execute(plan, List.of()));
                    new Thread(result).start();
                    check(received.await(TIMEOUT, TimeUnit.MILLISECONDS));
                    try {
                        session.cancel(plan);
                        throw new AssertionError("Принят чужой номер отмены");
                    } catch (SQLNonTransientConnectionException expected) {
                        check(!session.isClosed());
                    }
                    check(session.cancel(plan));
                    check(result.get(TIMEOUT, TimeUnit.MILLISECONDS) instanceof V6Session.Cursor);
                    check(!session.cancel(plan));
                }
            });
        }
    }

    public static void main(String[] args) throws Exception {
        frames();
        results();
        values();
        cancellation();
        jdbcCounts();
        for (Failure failure : Failure.values()) jdbcCommitFailure(failure);
        jdbcDdlFailure();
        dictionaryFailure();
        System.out.println("OK проверка кадров, обрывов и значений v6");
        V7PeerTest.run();
        V8PeerTest.run();
        V9PeerTest.run();
        V10PeerTest.run();
        V11PeerTest.run();
        V12PeerTest.run();
        CallCodecTest.run();
        CallPeerTest.run();
    }
}
