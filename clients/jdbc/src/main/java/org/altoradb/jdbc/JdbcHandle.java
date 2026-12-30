package org.altoradb.jdbc;

import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.sql.SQLClientInfoException;
import java.sql.SQLException;
import java.sql.SQLFeatureNotSupportedException;
import java.util.Map;

/**
 * Частичная реализация интерфейсов JDBC. Для неизвестных методов, включая
 * методы по умолчанию, вместо фиктивного значения всегда возвращаем ошибку.
 * Весь вызов (включая пару E + COMMIT) занимает монитор общей сессии.
 */
abstract class JdbcHandle<T> implements InvocationHandler {
    final V6Session session;
    final T jdbc;
    volatile boolean closed;

    JdbcHandle(V6Session session, Class<? extends T> type) {
        this.session = session;
        jdbc = type.cast(Proxy.newProxyInstance(type.getClassLoader(), new Class<?>[]{type}, this));
    }

    static SQLFeatureNotSupportedException unsupported(String method) {
        return new SQLFeatureNotSupportedException("Операция не поддерживается: " + method, "0A000");
    }

    abstract Object call(String method, Object[] args) throws SQLException;
    abstract void close() throws SQLException;

    void cancel() throws SQLException { throw unsupported("cancel"); }

    private boolean isClosed() { return closed || session.isClosed(); }

    @Override public final Object invoke(Object proxy, Method method, Object[] args) throws SQLException {
        String name = method.getName();
        switch (name) {
            case "equals": return proxy == args[0];
            case "hashCode": return System.identityHashCode(proxy);
            case "toString": return getClass().getSimpleName();
            case "isClosed": return isClosed();
            case "isWrapperFor": return args[0] instanceof Class<?> type && type.isInstance(proxy);
            case "unwrap":
                if (args[0] instanceof Class<?> type && type.isInstance(proxy)) return proxy;
                throw unsupported(name);
            case "setClientInfo":
                // У этого метода более узкий контракт исключений, чем у остального JDBC.
                throw new SQLClientInfoException("Свойства клиента не поддерживаются", Map.of());
            case "cancel":
                if (isClosed()) throw new SQLException("Оператор закрыт");
                cancel();
                return null;
            default: break;
        }
        synchronized (session) {
            if (name.equals("close")) {
                close();
                return null;
            }
            // getDriverMajorVersion и getDriverMinorVersion не допускают SQLException.
            if (isClosed() && method.getExceptionTypes().length != 0) {
                if (name.equals("isValid")) return false;
                throw new SQLException("Ресурс JDBC закрыт");
            }
            return call(name, args == null ? new Object[0] : args);
        }
    }
}
