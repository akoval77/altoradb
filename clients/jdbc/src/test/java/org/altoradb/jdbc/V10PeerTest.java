package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.sql.JDBCType;
import java.sql.SQLDataException;
import java.sql.SQLException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Collections;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.*;
import static org.altoradb.jdbc.V9PeerTest.*;

/** Эталон E собирается независимо от кодека драйвера. */
final class V10PeerTest {
    private static final BigInteger LIMIT = BigInteger.TEN.pow(38);
    private static final BigDecimal LARGE = new BigDecimal(LIMIT.subtract(BigInteger.ONE), 38);
    private static final BigDecimal SMALL = new BigDecimal("-1.2300");
    private static final BigDecimal TINY = new BigDecimal(BigInteger.ONE, Integer.MAX_VALUE);
    private static final BigDecimal HUGE = new BigDecimal(BigInteger.ONE.negate(), Integer.MIN_VALUE);
    private static final BigDecimal ZERO = new BigDecimal(BigInteger.ZERO, Integer.MIN_VALUE);
    private static final LocalDateTime DATE = LocalDateTime.of(2024, 2, 29, 1, 2, 3);

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v10");
    }

    private static void invalid(Action action) throws SQLException {
        try {
            action.run();
            throw new AssertionError("Принято недопустимое число");
        } catch (SQLDataException expected) {
            check("22003".equals(expected.getSQLState()));
        }
    }

    private static void prepare(Socket socket, int version, int mask, int count) throws Exception {
        send(socket, hello(version, mask));
        read(socket, 'P', 1);
        var p = ok(1).putLong(1).put((byte) 2).putInt(0).putInt(count);
        for (int i = 1; i <= count; i++) {
            byte[] name = ("P" + i).getBytes(US_ASCII);
            p.put((byte) name.length).put(name);
        }
        send(socket, p);
    }

    private static void number(ByteBuffer e, BigDecimal expected) {
        check(e.get() == 5);
        byte[] coefficient = new byte[16];
        for (int i = 15; i >= 0; i--) coefficient[i] = e.get();
        check(new BigInteger(coefficient).equals(expected.unscaledValue()));
        check(e.getInt() == expected.scale());
    }

    private static void bindings() throws Exception {
        test(10, socket -> {
            prepare(socket, 10, 511, 6);
            for (int request = 2; request <= 4; request++) {
                var e = read(socket, 'E', request);
                check(e.getLong() == 1 && e.getInt() == 6);
                if (request < 4) {
                    number(e, SMALL);
                    number(e, LARGE);
                    number(e, LARGE.negate());
                    number(e, ZERO);
                } else {
                    number(e, TINY);
                    number(e, HUGE);
                    number(e, new BigDecimal("1E+2"));
                    number(e, BigDecimal.ONE);
                }
                check(e.get() == 4 && e.getShort() == 2024 && e.get() == 2 && e.get() == 29);
                check(e.get() == 1 && e.get() == 2 && e.get() == 3);
                if (request < 4) check(e.get() == 0);
                else check(e.get() == 1 && e.getLong() == -128);
                check(!e.hasRemaining());
                send(socket, ok(request).put((byte) 2).putLong(1));
            }
            finish(socket, 5);
        }, port -> {
            try (var c = connect(port, 10); var s = c.prepareStatement("insert into app.t values (?,?,?,?,?,?)")) {
                c.setAutoCommit(false);
                s.setBigDecimal(1, SMALL);
                s.setObject(2, LARGE);
                s.setObject(3, LARGE.negate(), Types.NUMERIC);
                s.setObject(4, ZERO, Types.DECIMAL);
                s.setObject(5, DATE, Types.TIMESTAMP);
                s.setNull(6, Types.NUMERIC);
                for (var n : List.of(new BigDecimal(LIMIT, 1), new BigDecimal(LIMIT.negate(), 39))) {
                    invalid(() -> s.setBigDecimal(1, n));
                    invalid(() -> s.setObject(1, n, Types.DECIMAL));
                }
                unsupported(() -> s.setObject(2, 1.0, Types.NUMERIC));
                unsupported(() -> s.setObject(2, SMALL, Types.DECIMAL, 1));
                check(s.executeUpdate() == 1 && s.executeUpdate() == 1);
                s.setObject(1, TINY, JDBCType.NUMERIC);
                s.setObject(2, HUGE, JDBCType.DECIMAL);
                s.setObject(3, new BigDecimal("1E+2"));
                s.setBigDecimal(4, BigDecimal.ONE);
                s.setObject(6, new BigDecimal("-128.00"), Types.TINYINT);
                for (int type : List.of(Types.TINYINT, Types.SMALLINT, Types.INTEGER, Types.BIGINT)) {
                    for (var n : List.of(SMALL, TINY, HUGE, new BigDecimal("9223372036854775808"))) {
                        invalid(() -> s.setObject(6, n, type));
                    }
                }
                invalid(() -> s.setObject(6, new BigDecimal("128"), Types.TINYINT));
                invalid(() -> s.setObject(6, new BigDecimal("32768"), Types.SMALLINT));
                invalid(() -> s.setObject(6, new BigDecimal("2147483648"), Types.INTEGER));
                check(s.executeUpdate() == 1);
            }
        });
    }

    private static void legacy(int version, int mask) throws Exception {
        test(version, socket -> {
            prepare(socket, version, mask, 1);
            var e = read(socket, 'E', 2);
            check(e.getLong() == 1 && e.getInt() == 1 && e.get() == 1 && e.getLong() == 1 && !e.hasRemaining());
            send(socket, ok(2).put((byte) 2).putLong(1));
            finish(socket, 3);
        }, port -> {
            try (var c = connect(port, version); var s = c.prepareStatement("insert into app.t values (?)")) {
                c.setAutoCommit(false);
                s.setBigDecimal(1, new BigDecimal("1.00"));
                invalid(() -> s.setBigDecimal(1, SMALL));
                invalid(() -> s.setObject(1, HUGE, Types.NUMERIC));
                check(s.executeUpdate() == 1);
            }
        });
    }

    static void run() throws Exception {
        for (var bad : List.of(hello(9, 511), hello(10, 255), hello(10, 1023),
                hello(10, 511).position(31), hello(10, 511).put((byte) 0),
                buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(10, bad);
        }
        legacy(6, 31);
        legacy(7, 63);
        legacy(8, 127);
        legacy(9, 255);
        bindings();
        var full = Wire.execute(1, Collections.nCopies(32, LARGE), 32, false, true).flip();
        check(full.remaining() == 693);
        full.position(21);
        for (int i = 0; i < 32; i++) number(full, LARGE);
        check(!full.hasRemaining());
        invalid(() -> Wire.execute(1, List.of(new BigDecimal(LIMIT)), 1, false, true));
        System.out.println("OK JDBC v10, согласование и точные привязки");
    }
}
