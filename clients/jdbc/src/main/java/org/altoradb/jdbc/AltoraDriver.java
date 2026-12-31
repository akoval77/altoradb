package org.altoradb.jdbc;

import java.sql.Connection;
import java.sql.Driver;
import java.sql.DriverManager;
import java.sql.DriverPropertyInfo;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.Properties;
import java.util.logging.Logger;
import java.util.regex.Pattern;

/** JDBC для локального altorad. Версия протокола и версия драйвера независимы. */
public final class AltoraDriver implements Driver {
    static final int MAJOR = 0;
    static final int MINOR = 1;
    private static final Pattern URL = Pattern.compile("jdbc:altoradb://127\\.0\\.0\\.1:([0-9]{1,5})");
    private static final String PROTOCOL = "protocolVersion";
    private static final int TIMEOUT_MS = 60000;

    static {
        try {
            DriverManager.registerDriver(new AltoraDriver());
        } catch (SQLException e) {
            throw new ExceptionInInitializerError(e);
        }
    }

    private static int port(String url) throws SQLException {
        if (url == null) throw new SQLException("Отсутствует URL");
        var match = URL.matcher(url);
        if (!match.matches()) return 0;
        int port = Integer.parseInt(match.group(1));
        return port <= 65535 ? port : 0;
    }

    @Override public boolean acceptsURL(String url) throws SQLException {
        return port(url) != 0;
    }

    @Override public Connection connect(String url, Properties info) throws SQLException {
        int port = port(url);
        if (port == 0) return null;
        int version = protocolVersion(info);
        return new JdbcConnection(new V6Session(port, TIMEOUT_MS, version), url).jdbc;
    }

    private static int protocolVersion(Properties info) throws SQLException {
        if (info == null) return 6;
        // stringPropertyNames() пропускает нестроковые значения, в том числе в defaults.
        java.util.Enumeration<?> keys;
        try {
            keys = info.propertyNames();
        } catch (ClassCastException e) {
            throw new SQLFeatureNotSupportedException("Имена параметров должны быть строками");
        }
        int version = 6;
        while (keys.hasMoreElements()) {
            String key = (String) keys.nextElement();
            String value = info.getProperty(key);
            if (value == null || (info.containsKey(key) && !(info.get(key) instanceof String)))
                throw new SQLFeatureNotSupportedException("Параметры подключения должны быть строками");
            if (key.equals(PROTOCOL)) {
                version = switch (value) {
                    case "6" -> 6;
                    case "7" -> 7;
                    case "8" -> 8;
                    case "9" -> 9;
                    case "10" -> 10;
                    case "11" -> 11;
                    default -> throw new SQLFeatureNotSupportedException("Допустимы protocolVersion 6, 7, 8, 9, 10 или 11");
                };
            } else if (key.equals("user") && ("ALTORA".equalsIgnoreCase(value) || value.isEmpty())) {
                continue;
            } else if (!key.equals("password") || !value.isEmpty()) {
                throw new SQLFeatureNotSupportedException("Параметры подключения и вход под другим именем недоступны");
            }
        }
        return version;
    }

    @Override public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
        var protocol = new DriverPropertyInfo(PROTOCOL, info == null ? "6" : info.getProperty(PROTOCOL, "6"));
        protocol.choices = new String[]{"6", "7", "8", "9", "10", "11"};
        protocol.description = "Версия протокола AltoraDB. Точные NUMBER и DATE в DUAL с v7, в таблицах с v8. Параметры DATE с v9, точные NUMBER с v10, сравнение DATE с параметром с v11.";
        return new DriverPropertyInfo[]{protocol};
    }

    @Override public int getMajorVersion() { return MAJOR; }
    @Override public int getMinorVersion() { return MINOR; }
    @Override public boolean jdbcCompliant() { return false; }
    @Override public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        throw new SQLFeatureNotSupportedException("Драйвер не ведёт журнал");
    }
}
