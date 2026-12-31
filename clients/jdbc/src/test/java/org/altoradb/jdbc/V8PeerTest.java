package org.altoradb.jdbc;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.sql.SQLException;
import java.util.List;

import static java.nio.charset.StandardCharsets.US_ASCII;
import static org.altoradb.jdbc.PeerTest.*;
import static org.altoradb.jdbc.V7PeerTest.*;

/** Отказ без смены версии и без выдачи части снимка словаря. */
final class V8PeerTest {
    private static ByteBuffer hello() {
        return buffer().put((byte) 0).put((byte) 8).putInt(127).putLong(9)
                .putShort((short) 65535).put(new byte[16]);
    }

    private static ByteBuffer dictionary() {
        var text = descriptor(2, 1, 0, 0, 30);
        var flag = descriptor(2, 1, 0, 0, 1);
        var optional = descriptor(1, 2, 19, 0, 8);
        return plan("OWNER", "TABLE_NAME", "COLUMN_NAME", "COLUMN_ID", "DATA_TYPE", "DATA_LENGTH",
                "NULLABLE", "PRIMARY_KEY", "DATA_PRECISION", "DATA_SCALE").putInt(0)
                .put(text).put(text).put(text).put(descriptor(1, 1, 19, 0, 8))
                .put(descriptor(2, 1, 0, 0, 8)).put(optional).put(flag).put(flag).put(optional).put(optional);
    }

    private static void text(ByteBuffer frame, String value) {
        frame.put((byte) 2).putInt(value.length()).put(value.getBytes(US_ASCII));
    }

    private static void number(ByteBuffer frame, Integer value) {
        if (value == null) frame.put((byte) 0);
        else frame.put((byte) 1).putLong(value);
    }

    private static void column(ByteBuffer frame, int position, String type, Integer length, Integer p, Integer s) {
        text(frame, "APP");
        text(frame, "T");
        text(frame, "C" + position);
        number(frame, position);
        text(frame, type);
        number(frame, length);
        text(frame, "Y");
        text(frame, "N");
        number(frame, p);
        number(frame, s);
    }

    private static void invalid(String type, Integer length, Integer p, Integer s) throws Exception {
        test(8, socket -> {
            send(socket, hello());
            var sql = US_ASCII.decode(read(socket, 'P', 1)).toString();
            if (!sql.contains("primary_key, data_precision, data_scale from sys.all_tab_columns"))
                throw new AssertionError("Неполная проекция словаря");
            send(socket, dictionary());
            read(socket, 'E', 2);
            send(socket, ok(2).put((byte) 1).putLong(7));
            read(socket, 'F', 3);
            var rows = ByteBuffer.allocate(256).order(ByteOrder.LITTLE_ENDIAN).put(ok(3).flip()).putInt(2);
            column(rows, 1, "NUMBER", null, 38, 38);
            column(rows, 2, type, length, p, s);
            send(socket, rows);
            close(socket, 4);
        }, port -> {
            try (var c = connect(port, 8)) {
                // Некорректная строка не проходит фильтр, но делает непригодным весь снимок.
                try {
                    c.getMetaData().getColumns(null, "APP", "T", "C1").close();
                    throw new AssertionError("Принят повреждённый словарь");
                } catch (SQLException e) {
                    if (c.isClosed()) throw e;
                }
            }
        });
    }

    static void run() throws Exception {
        for (var bad : List.of(hello().put(1, (byte) 7), hello().putInt(2, 63), hello().putInt(2, 255),
                hello().position(31), buffer().put((byte) 1).put("BAD_VERSION".getBytes(US_ASCII)))) {
            reject(8, bad);
        }
        invalid("NUMBER", null, null, 0);
        invalid("NUMBER", null, 19, null);
        invalid("NUMBER", null, 0, 0);
        invalid("NUMBER", null, 39, 0);
        invalid("NUMBER", null, 5, -1);
        invalid("NUMBER", null, 5, 6);
        invalid("NUMBER", 8, null, null);
        invalid("DATE", 7, null, null);
        invalid("DATE", null, 19, 0);
        invalid("VARCHAR2", 8, 5, 2);
        invalid("VARCHAR2", null, null, null);
        System.out.println("OK согласование JDBC v8 и отказ при ошибках словаря");
    }
}
