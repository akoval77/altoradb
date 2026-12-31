package org.altoradb.jdbc;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.sql.JDBCType;
import java.sql.SQLDataException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.Arrays;
import java.util.List;
import java.util.Properties;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.*;
import static org.altoradb.jdbc.V9PeerTest.*;

final class V11PeerTest {
    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("Нарушение контракта JDBC v11");
    }

    private static void bindings() throws Exception {
        test(11, socket -> {
            send(socket, hello(11, 1023));
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 4).putInt(0).putInt(1).put(new byte[]{2, 'P', '1'}));
            for (int request = 2; request <= 4; request++) {
                var e = read(socket, 'E', request);
                check(e.getLong() == 1 && e.getInt() == 1);
                if (request == 3) {
                    check(e.get() == 0);
                } else {
                    check(e.get() == 4 && e.getShort() == 2024 && e.get() == 2 && e.get() == 29);
                    check(e.get() == 23 && e.get() == 59 && e.get() == (request == 2 ? 58 : 59));
                }
                check(!e.hasRemaining());
                send(socket, ok(request).put((byte) 2).putLong(request == 3 ? 0 : 1));
            }
            finish(socket, 5);
        }, port -> {
            try (var c = connect(port, 11); var s = c.prepareStatement("delete from app.t where d=?")) {
                c.setAutoCommit(false);
                var date = LocalDateTime.of(2024, 2, 29, 23, 59, 58);
                s.setObject(1, date);
                for (var bad : List.of(date.withNano(1), date.withYear(0), date.withYear(10000))) {
                    try {
                        s.setObject(1, bad, Types.TIMESTAMP);
                        throw new AssertionError("Принята недопустимая дата");
                    } catch (SQLDataException expected) {
                        check("22007".equals(expected.getSQLState()));
                    }
                }
                unsupported(() -> s.setObject(1, date, Types.DATE));
                check(s.executeUpdate() == 1);
                s.setNull(1, Types.TIMESTAMP);
                check(s.executeUpdate() == 0);
                s.setObject(1, date.plusSeconds(1), JDBCType.TIMESTAMP);
                check(s.executeUpdate() == 1);
            }
        });
    }

    private static void extensions() throws Exception {
        var driver = new AltoraDriver();
        var options = new Properties();
        options.setProperty("protocolVersion", "11");
        var info = driver.getPropertyInfo(null, options);
        check(info.length == 2 && "protocolExtensions".equals(info[1].name) && !info[1].required);
        check("512".equals(info[1].value));
        check(Arrays.equals(info[1].choices, new String[]{"0", "512", "1024", "1536"}));
        for (int extensions : List.of(0, 512, 1024, 1536)) {
            options.setProperty("protocolExtensions", Integer.toString(extensions));
            check(Integer.toString(extensions).equals(driver.getPropertyInfo(null, new Properties(options))[1].value));
            int mask = 511 | extensions;
            for (int wrong : List.of(mask ^ 1, mask ^ 512, mask ^ 1024, mask | 2048)) {
                reject(11, extensions, hello(11, wrong));
            }
            reject(11, extensions, buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)));
            test(11, extensions, socket -> {
                send(socket, hello(11, mask));
                read(socket, 'C', 1);
                send(socket, ok(1));
            }, port -> {
                try (var c = connect(port, 11, extensions)) {
                    check(!c.isClosed());
                }
            });
        }
    }

    private static void numbers(int extensions) throws Exception {
        var precise = new BigDecimal(BigInteger.ONE.subtract(BigInteger.TEN.pow(38)), 36);
        var exponent = new BigDecimal("1E+2");
        test(11, extensions, socket -> {
            send(socket, hello(11, 511 | extensions));
            read(socket, 'P', 1);
            send(socket, ok(1).putLong(1).put((byte) 4).putInt(0).putInt(1).put(new byte[]{2, 'P', '1'}));
            for (int request = 2; request <= 4; request++) {
                var e = read(socket, 'E', request);
                check(e.getLong() == 1 && e.getInt() == 1);
                if (request == 4) check(e.get() == 0);
                else V10PeerTest.number(e, request == 2 ? precise : exponent);
                check(!e.hasRemaining());
                send(socket, ok(request).put((byte) 2).putLong(0));
            }
            finish(socket, 5);
        }, port -> {
            try (var c = connect(port, 11, extensions);
                 var s = c.prepareStatement("delete from app.t where amount=?")) {
                c.setAutoCommit(false);
                s.setBigDecimal(1, precise);
                V10PeerTest.invalid(() -> s.setBigDecimal(1, new BigDecimal(BigInteger.TEN.pow(38), 37)));
                unsupported(() -> s.setObject(1, 1.0, JDBCType.NUMERIC));
                check(s.executeUpdate() == 0);
                s.setObject(1, exponent, JDBCType.DECIMAL);
                check(s.executeUpdate() == 0);
                s.setNull(1, Types.NUMERIC);
                check(s.executeUpdate() == 0);
            }
        });
    }

    static void run() throws Exception {
        for (var bad : List.of(hello(10, 1023), hello(11, 511), hello(11, 512), hello(11, 2047),
                hello(11, 1023).position(31), hello(11, 1023).put((byte) 0),
                buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(11, bad);
        }
        bindings();
        extensions();
        numbers(1024);
        numbers(1536);
        System.out.println("OK JDBC v11, согласование расширений, DATE и NUMBER");
    }
}
