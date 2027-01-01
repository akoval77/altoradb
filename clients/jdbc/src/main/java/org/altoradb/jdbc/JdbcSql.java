package org.altoradb.jdbc;

import java.sql.SQLException;
import java.sql.SQLDataException;
import java.sql.SQLSyntaxErrorException;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.regex.Pattern;

/** Лексический проход до отправки SQL. Грамматику и права доступа проверяет сервер. */
record JdbcSql(String text, List<String> words, List<String> parameters, boolean packageDdl) {
    private static final String NAME = "[A-Z][A-Z0-9_$]{0,29}";
    private static final Pattern CALL = Pattern.compile(
            "\\s*BEGIN\\s+(?:" + NAME + "\\s*\\.\\s*)?(" + NAME + ")\\s*\\.\\s*" + NAME
            + "\\s*\\(\\s*\\?(?:\\s*,\\s*\\?){1,3}\\s*\\)\\s*;\\s*END\\s*;\\s*", Pattern.CASE_INSENSITIVE);

    static JdbcSql call(String sql) throws SQLException {
        if (sql == null || sql.length() > 65536) throw new SQLDataException("Недопустимый текст SQL");
        var match = CALL.matcher(sql);
        if (!match.matches() || match.group(1).equalsIgnoreCase("DBMS_OUTPUT")) {
            throw JdbcHandle.unsupported("Форма вызова процедуры");
        }
        return parse(sql, true);
    }

    boolean ddl() { return packageDdl || words.get(0).equals("CREATE") || words.get(0).equals("DROP"); }

    private static boolean packagePrefix(List<String> words) {
        return words.equals(List.of("CREATE", "PACKAGE"))
                || words.equals(List.of("ALTER", "PACKAGE"))
                || words.equals(List.of("CREATE", "OR", "REPLACE", "PACKAGE"));
    }

    int packagePart() {
        if (words.get(0).equals("ALTER")) {
            // COMPILE SPECIFICATION или COMPILE BODY, в том числе с именем схемы.
            return words.get(words.size() - 1).equals("BODY") ? 2 : 1;
        }
        int target = words.indexOf("PACKAGE") + 1;
        // В CREATE PACKAGE BODY.p токен BODY обозначает схему.
        boolean body = target < words.size() && words.get(target).equals("BODY")
                && (target + 1 == words.size() || !words.get(target + 1).equals("."));
        return body ? 2 : 1;
    }

    boolean transaction() {
        return switch (words.get(0)) {
            case "COMMIT", "ROLLBACK", "SAVEPOINT" -> true;
            default -> false;
        };
    }

    static JdbcSql parse(String sql, boolean packages) throws SQLException {
        if (sql == null || sql.length() > 65536) throw new SQLDataException("Недопустимый текст SQL");
        List<String> words = new ArrayList<>(4);
        List<String> parameters = new ArrayList<>();
        StringBuilder out = new StringBuilder();
        boolean packageDdl = false;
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
                if (!packageDdl || i == sql.length() || sql.charAt(i) != '=') {
                    throw JdbcHandle.unsupported("Именованные привязки");
                }
                i++;
            } else if (ch == '.' && packageDdl && words.size() < 7) {
                words.add(".");
            } else if (Character.isLetter(ch)) {
                while (i < sql.length()) {
                    char c = sql.charAt(i);
                    if (c != '$' && c != '_' && !Character.isLetterOrDigit(c)) break;
                    i++;
                }
                // Самый длинный заголовок пакета — ALTER PACKAGE schema . name COMPILE BODY.
                if (words.size() < (packageDdl ? 7 : 4)) {
                    String word = sql.substring(begin, i).toUpperCase(Locale.ROOT);
                    words.add(word);
                    if (packages && word.equals("PACKAGE") && packagePrefix(words)) packageDdl = true;
                }
            }
            out.append(sql, begin, i);
        }
        if (words.isEmpty()) throw new SQLSyntaxErrorException("Нет команды SQL");
        JdbcSql result = new JdbcSql(out.toString(), List.copyOf(words), List.copyOf(parameters), packageDdl);
        if ((result.ddl() || result.transaction()) && !parameters.isEmpty()) {
            throw JdbcHandle.unsupported("Параметры в DDL и управлении транзакциями");
        }
        return result;
    }
}
