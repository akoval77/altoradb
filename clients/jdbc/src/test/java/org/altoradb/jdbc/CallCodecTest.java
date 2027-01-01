package org.altoradb.jdbc;

import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.sql.SQLDataException;
import java.sql.SQLNonTransientConnectionException;
import java.util.Arrays;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V9PeerTest.finish;
import static org.altoradb.jdbc.V9PeerTest.hello;

/** Проверяем кодек v12 по независимым кадрам, без разбора SQL в CallableStatement. */
final class CallCodecTest {
    private static final String CALL = "BEGIN app.pkg.proc(:P1,:P2,:P3,:P4); END;";
    private static final String LIMIT = "𐌀".repeat(8191) + "яa";
    private static final long WIDE = 1L << 40;

    private static void check(boolean valid) {
        if (!valid) throw new AssertionError("Нарушение контракта кодека вызова");
    }

    private static void prepare(Socket socket) throws Exception {
        send(socket, hello(12, 4095));
        check(US_ASCII.decode(read(socket, 'P', 1)).toString().equals(CALL));
        send(socket, ok(1).putLong(1).put((byte) 5).putInt(0).putInt(4)
                .put(new byte[]{2, 'P', '1', 2, 'P', '2', 2, 'P', '3', 2, 'P', '4'})
                .put((byte) 2).putInt(0).put((byte) 1).putInt(32767)
                .put((byte) 2).putInt(32767).put((byte) 1).putInt(0));
    }

    private static void execute(Socket socket, int request, String text, Long number) throws Exception {
        var e = read(socket, 'E', request);
        check(e.getLong() == 1 && e.getInt() == 4);
        check(e.get() == 2 && e.getInt() == 8 && e.get() == 1);
        if (text == null) {
            check(e.get() == 0);
        } else {
            byte[] bytes = text.getBytes(UTF_8);
            check(e.get() == 2 && e.getInt() == bytes.length);
            check(e.slice(e.position(), bytes.length).equals(ByteBuffer.wrap(bytes)));
            e.position(e.position() + bytes.length);
        }
        check(e.get() == 2 && e.getInt() == 32767 && e.get() == 1);
        if (number == null) check(e.get() == 0);
        else check(e.get() == 1 && e.getLong() == number);
        check(!e.hasRemaining());
    }

    private static ByteBuffer outputs(int request) {
        return ok(request).put((byte) 3).putInt(2);
    }

    private static ByteBuffer text(int request, byte[] bytes) {
        return ByteBuffer.allocate(28 + bytes.length).order(ByteOrder.LITTLE_ENDIAN)
                .put(outputs(request).flip()).put((byte) 1).putLong(-WIDE)
                .put((byte) 2).putInt(bytes.length).put(bytes);
    }

    private static void values() throws Exception {
        check(LIMIT.getBytes(UTF_8).length == 32767);
        test(12, socket -> {
            prepare(socket);
            execute(socket, 2, LIMIT, WIDE);
            send(socket, text(2, LIMIT.getBytes(UTF_8)));
            execute(socket, 3, null, 0L);
            send(socket, outputs(3).put((byte) 1).putLong(0).put((byte) 0));
            execute(socket, 4, null, null);
            send(socket, outputs(4).put((byte) 0).put((byte) 2).putInt(1).put((byte) 'x'));
            finish(socket, 5);
        }, port -> {
            try (var session = new V6Session(port, 5000, 12)) {
                var plan = session.prepareCall(CALL, 4);
                // Отказы до E не резервируют request_id.
                for (var invalid : List.of(List.of(LIMIT + "a", 1L), List.of("a\0b", 1L),
                        List.of("\ud800", 1L), List.of("\udc00", 1L), List.of(1L, 1L),
                        List.of("a", ""), List.of("a"), List.of("a", 1L, 2L))) {
                    try {
                        session.executeCall(plan, invalid);
                        throw new AssertionError("Приняты ошибочные IN");
                    } catch (SQLDataException expected) {
                        check(!session.isClosed());
                    }
                }
                check(session.executeCall(plan, List.of(LIMIT, WIDE)).equals(List.of(-WIDE, LIMIT)));
                check(session.executeCall(plan, List.of("", 0L)).equals(Arrays.asList(0L, null)));
                check(session.executeCall(plan, Arrays.asList(null, null)).equals(Arrays.asList(null, "x")));
                session.release(plan);
            }
        });
    }

    private static void broken(Step<Socket> reply) throws Exception {
        test(12, socket -> {
            prepare(socket);
            execute(socket, 2, null, WIDE);
            reply.run(socket);
            check(socket.getInputStream().read() == -1);
        }, port -> {
            try (var session = new V6Session(port, 5000, 12)) {
                var plan = session.prepareCall(CALL, 4);
                try {
                    session.executeCall(plan, List.of("", WIDE));
                    throw new AssertionError("Возвращён повреждённый или неполный набор OUT");
                } catch (SQLNonTransientConnectionException expected) {
                    check(session.isClosed() && "08006".equals(expected.getSQLState()));
                }
            }
        });
    }

    static void run() throws Exception {
        values();
        for (var bad : List.of(outputs(2).put(9, (byte) 2), outputs(2).putInt(10, 1).put((byte) 0),
                outputs(2).putInt(10, 3).put(new byte[3]),
                outputs(2).put((byte) 2).putInt(1).put((byte) 'x').put((byte) 0),
                outputs(2).put((byte) 1).putLong(1).put((byte) 1).putLong(2),
                outputs(2).put((byte) 1).putLong(1), outputs(2).put(new byte[3]),
                text(2, new byte[0]), text(2, new byte[]{0}), text(2, new byte[]{(byte) 0xff}),
                text(2, (LIMIT + "a").getBytes(UTF_8)), text(2, new byte[]{'x'}).putInt(24, -1),
                text(2, new byte[]{'x'}).putInt(24, 2))) {
            broken(socket -> send(socket, bad));
        }
        // Обрыв кадра после первого корректного OUT.
        broken(socket -> {
            var partial = outputs(2).put((byte) 1).putLong(1);
            var out = socket.getOutputStream();
            out.write(buffer().putInt(partial.position() + 1).array(), 0, 4);
            out.write(partial.array(), 0, partial.position());
            socket.shutdownOutput();
        });
        System.out.println("OK JDBC v12, кодек IN и OUT пакетов");
    }
}
