package org.altoradb.jdbc;

import java.sql.JDBCType;
import java.sql.SQLDataException;
import java.sql.Types;
import java.time.LocalDateTime;
import java.util.List;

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

    static void run() throws Exception {
        for (var bad : List.of(hello(10, 1023), hello(11, 511), hello(11, 512), hello(11, 2047),
                hello(11, 1023).position(31), hello(11, 1023).put((byte) 0),
                buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(11, bad);
        }
        bindings();
        System.out.println("OK JDBC v11, согласование расширения и передача DATE");
    }
}
