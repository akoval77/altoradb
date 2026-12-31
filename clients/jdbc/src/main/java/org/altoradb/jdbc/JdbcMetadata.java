package org.altoradb.jdbc;

import java.sql.Connection;
import java.sql.DatabaseMetaData;
import java.sql.ResultSet;
import java.sql.SQLException;
import java.util.List;
import java.util.regex.Pattern;

/** Возможности локального клиента v6–v11 и словарь текущей сессии. */
final class JdbcMetadata extends JdbcHandle<DatabaseMetaData> {
    private static final Pattern VERSION = Pattern.compile("AltoraDB Database (([0-9]{1,9})\\.([0-9]{1,9})\\.[0-9]+)");
    private final JdbcConnection connection;
    private final JdbcDictionary dictionary;
    private final String url;

    JdbcMetadata(JdbcConnection connection, String url) {
        super(connection.session, DatabaseMetaData.class);
        this.connection = connection;
        this.dictionary = new JdbcDictionary(connection);
        this.url = url;
    }

    private String scalar(String sql) throws SQLException {
        try (var statement = connection.jdbc.createStatement(); var rows = statement.executeQuery(sql)) {
            if (!rows.next()) throw new SQLException("Отсутствует служебная строка");
            String value = rows.getString(1);
            if (value == null || rows.next()) throw new SQLException("Неверный служебный результат");
            return value;
        }
    }

    private String version(int group) throws SQLException {
        var match = VERSION.matcher(scalar("select banner from sys.v$version"));
        if (!match.matches()) throw new SQLException("Неизвестный формат версии сервера");
        return match.group(group);
    }

    @Override Object call(String method, Object[] args) throws SQLException {
        return switch (method) {
            case "getConnection" -> connection.jdbc;
            case "getURL" -> url;
            case "getUserName" -> scalar("select user from sys.dual");
            case "getDatabaseProductName" -> "AltoraDB";
            case "getDatabaseProductVersion" -> version(1);
            case "getDatabaseMajorVersion" -> Integer.parseInt(version(2));
            case "getDatabaseMinorVersion" -> Integer.parseInt(version(3));
            case "getDriverName" -> "AltoraDB JDBC";
            case "getDriverVersion" -> AltoraDriver.MAJOR + "." + AltoraDriver.MINOR;
            case "getDriverMajorVersion" -> AltoraDriver.MAJOR;
            case "getDriverMinorVersion" -> AltoraDriver.MINOR;
            case "getJDBCMajorVersion" -> 4;
            case "getJDBCMinorVersion" -> 3;
            case "getIdentifierQuoteString" -> " ";
            case "getExtraNameCharacters" -> "$";
            case "getSearchStringEscape" -> "\\";
            case "getSchemaTerm" -> "schema";
            case "getMaxSchemaNameLength", "getMaxTableNameLength", "getMaxColumnNameLength" -> 30;
            case "getMaxColumnsInTable", "getMaxColumnsInSelect" -> 32;
            case "getMaxStatements" -> 16;
            case "getDefaultTransactionIsolation" -> Connection.TRANSACTION_READ_COMMITTED;
            case "supportsTransactionIsolationLevel" -> (int) args[0] == Connection.TRANSACTION_READ_COMMITTED;
            case "getResultSetHoldability" -> ResultSet.HOLD_CURSORS_OVER_COMMIT;
            case "supportsResultSetHoldability" -> (int) args[0] == ResultSet.HOLD_CURSORS_OVER_COMMIT;
            case "supportsResultSetType" -> (int) args[0] == ResultSet.TYPE_FORWARD_ONLY;
            case "supportsResultSetConcurrency" -> (int) args[0] == ResultSet.TYPE_FORWARD_ONLY
                    && (int) args[1] == ResultSet.CONCUR_READ_ONLY;
            case "supportsTransactions", "supportsDataManipulationTransactionsOnly",
                    "dataDefinitionCausesTransactionCommit", "supportsSavepoints",
                    "supportsOpenCursorsAcrossCommit", "supportsOpenCursorsAcrossRollback",
                    "supportsOpenStatementsAcrossCommit", "supportsOpenStatementsAcrossRollback",
                    "storesUpperCaseIdentifiers", "supportsSchemasInDataManipulation",
                    "supportsSchemasInTableDefinitions" -> true;
            case "isReadOnly", "supportsDataDefinitionAndDataManipulationTransactions",
                    "dataDefinitionIgnoredInTransactions", "supportsBatchUpdates", "supportsGetGeneratedKeys",
                    "supportsMultipleResultSets", "supportsMultipleOpenResults", "supportsStoredProcedures",
                    "supportsNamedParameters", "supportsPositionedUpdate", "supportsPositionedDelete",
                    "supportsMixedCaseIdentifiers", "storesMixedCaseIdentifiers", "storesLowerCaseIdentifiers",
                    "supportsMixedCaseQuotedIdentifiers", "storesMixedCaseQuotedIdentifiers",
                    "storesUpperCaseQuotedIdentifiers", "storesLowerCaseQuotedIdentifiers",
                    "supportsCatalogsInDataManipulation", "supportsCatalogsInTableDefinitions",
                    "supportsAlterTableWithAddColumn", "supportsAlterTableWithDropColumn",
                    "supportsLikeEscapeClause", "supportsANSI92EntryLevelSQL",
                    "supportsANSI92IntermediateSQL", "supportsANSI92FullSQL", "supportsMinimumSQLGrammar",
                    "supportsCoreSQLGrammar", "supportsExtendedSQLGrammar" -> false;
            case "getCatalogs" -> connection.snapshot(JdbcDictionary.CATALOGS, List.of());
            case "getTypeInfo" -> dictionary.typeInfo();
            case "getTableTypes" -> connection.snapshot(JdbcDictionary.TYPES, List.of(List.of("TABLE")));
            case "getSchemas" -> args.length == 0 ? dictionary.schemas(null, null)
                    : dictionary.schemas((String) args[0], (String) args[1]);
            case "getTables" -> dictionary.tables((String) args[0], (String) args[1],
                    (String) args[2], (String[]) args[3]);
            case "getColumns" -> dictionary.columns((String) args[0], (String) args[1],
                    (String) args[2], (String) args[3]);
            case "getPrimaryKeys" -> dictionary.keys((String) args[0], (String) args[1], (String) args[2]);
            default -> throw unsupported(method);
        };
    }

    // DatabaseMetaData не имеет close и не держит открытых планов.
    @Override void close() {}
}
