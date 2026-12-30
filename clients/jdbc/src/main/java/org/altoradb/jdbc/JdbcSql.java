package org.altoradb.jdbc;

import java.sql.SQLException;
import java.sql.SQLDataException;
import java.sql.SQLSyntaxErrorException;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/** Лексический проход до P. Грамматику и права доступа проверяет сервер. */
record JdbcSql(String text, List<String> words, List<String> parameters) {
    boolean ddl() { return words.get(0).equals("CREATE") || words.get(0).equals("DROP"); }

    boolean transaction() {
        return switch (words.get(0)) {
            case "COMMIT", "ROLLBACK", "SAVEPOINT" -> true;
            default -> false;
        };
    }

    static JdbcSql parse(String sql) throws SQLException {
        if (sql == null || sql.length() > 65536) throw new SQLDataException("Недопустимый текст SQL");
        List<String> words = new ArrayList<>(4);
        List<String> parameters = new ArrayList<>();
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < sql.length();) {
            int begin = i;
            char ch = sql.charAt(i++);
            if (sql.startsWith("--", begin)) {
                while (i < sql.length() && sql.charAt(i) != '\r' && sql.charAt(i) != '\n') i++;
            } else if (sql.startsWith("/*", begin)) {
                int end = sql.indexOf("*/", begin + 2);
                if (end < 0) throw new SQLSyntaxErrorException("Комментарий не закрыт");
                i = end + 2;
            } else if (ch == '\'' || ch == '"') {
                // Удвоенная кавычка находится между двумя соседними фрагментами.
                int end = sql.indexOf(ch, i);
                if (end < 0) throw new SQLSyntaxErrorException("Кавычка не закрыта");
                i = end + 1;
            } else if (ch == '?') {
                if (parameters.size() >= 32) throw new SQLDataException("Слишком много параметров");
                String name = "P" + (parameters.size() + 1);
                out.append(':').append(name);
                parameters.add(name);
                continue;
            } else if (ch == ':') {
                throw JdbcHandle.unsupported("Именованные привязки");
            } else if (Character.isLetter(ch)) {
                while (i < sql.length()) {
                    char c = sql.charAt(i);
                    if (c != '$' && c != '_' && !Character.isLetterOrDigit(c)) break;
                    i++;
                }
                // Для маршрутизации и ROLLBACK TO SAVEPOINT достаточно четырёх слов.
                if (words.size() < 4) words.add(sql.substring(begin, i).toUpperCase(Locale.ROOT));
            }
            out.append(sql, begin, i);
        }
        if (words.isEmpty()) throw new SQLSyntaxErrorException("Нет команды SQL");
        JdbcSql result = new JdbcSql(out.toString(), List.copyOf(words), List.copyOf(parameters));
        if ((result.ddl() || result.transaction()) && !parameters.isEmpty()) {
            throw JdbcHandle.unsupported("Параметры в DDL и управлении транзакциями");
        }
        return result;
    }
}
