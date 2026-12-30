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
        if (info != null) {
            for (String key : info.stringPropertyNames()) {
                String value = info.getProperty(key);
                if (key.equals("user") && ("ALTORA".equalsIgnoreCase(value) || value.isEmpty())) continue;
                if (key.equals("password") && value.isEmpty()) continue;
                throw new SQLFeatureNotSupportedException("Параметры подключения и вход под другим именем недоступны");
            }
        }
        return new JdbcConnection(new V6Session(port, TIMEOUT_MS), url).jdbc;
    }

    @Override public DriverPropertyInfo[] getPropertyInfo(String url, Properties info) {
        return new DriverPropertyInfo[0];
    }

    @Override public int getMajorVersion() { return MAJOR; }
    @Override public int getMinorVersion() { return MINOR; }
    @Override public boolean jdbcCompliant() { return false; }
    @Override public Logger getParentLogger() throws SQLFeatureNotSupportedException {
        throw new SQLFeatureNotSupportedException("Драйвер не ведёт журнал");
    }
}
