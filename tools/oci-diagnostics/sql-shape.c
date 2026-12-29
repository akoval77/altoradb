// Local diagnostics only. No SQL execution, copying of words or allocation.
#include "sql-shape.h"
#include <stdbool.h>
#include <string.h>

typedef struct {
    const char *p;
    size_t n;
} Token;

static char upper(char c) {
    return c>='a' && c<='z' ? c-'a'+'A' : c;
}

static bool word(char c) {
    c=upper(c);
    return (c>='A' && c<='Z') || (c>='0' && c<='9') || c=='_' || c=='$' || c=='#';
}

static bool is(Token t,const char *name) {
    if (t.n!=strlen(name)) return false;
    for (size_t i=0;i<t.n;i++)
        if (upper(t.p[i])!=name[i]) return false;
    return true;
}

static bool space(char c) {
    return c==' ' || (c>='\t' && c<='\r');
}

// Consume a literal or quoted identifier as one opaque token. An unterminated
// quote hides the whole remainder, even if it contains a plausible keyword.
static const char *quoted(const char *p,const char *end,bool alternative) {
    char close=*p++;
    if (alternative && p<end) {
        close=*p++;
        switch (close) {
            case '[': close=']'; break;
            case '(': close=')'; break;
            case '{': close='}'; break;
            case '<': close='>'; break;
        }
    }
    while (p<end) {
        if (*p++!=close) continue;
        if (alternative) {
            if (p<end && *p=='\'') return p+1;
        } else {
            if (p==end || *p!=close) return p;
            ++p;
        }
    }
    return end;
}

static Token next(const char **cursor,const char *end) {
    const char *p=*cursor;
    while (p<end) {
        if (space(*p)) ++p;
        else if (end-p>=2 && p[0]=='-' && p[1]=='-') {
            p+=2;
            while (p<end && *p!='\r' && *p!='\n') ++p;
        } else if (end-p>=2 && p[0]=='/' && p[1]=='*') {
            p+=2;
            while (end-p>=2 && !(p[0]=='*' && p[1]=='/')) ++p;
            p=end-p>=2 ? p+2 : end;
        } else break;
    }
    const char *start=p;
    if (end-p>=2 && *p==':' && word(p[1])) {
        ++p;
        while (p<end && word(*p)) ++p;
    } else if (p<end && word(*p)) {
        while (p<end && word(*p)) ++p;
        Token t={start,p-start};
        if (p<end && *p=='\'' && (is(t,"Q") || is(t,"NQ")))
            p=quoted(p,end,true);
    } else if (p<end && (*p=='\'' || *p=='"')) p=quoted(p,end,false);
    else if (end-p>=2 && p[0]=='=' && p[1]=='>') p+=2;
    else if (p<end) ++p;
    *cursor=p;
    return (Token){start,p-start};
}

static SqlKind kind(Token first,Token second) {
    if (!first.n) return SK_NONE;
    if (is(first,"SELECT")) return SK_SELECT;
    if (is(first,"WITH")) return SK_WITH;
    if (is(first,"ALTER") && is(second,"SESSION")) return SK_ALTER_SESSION;
    if (is(first,"BEGIN") || is(first,"DECLARE")) return SK_PLSQL;
    if (is(first,"CALL")) return SK_CALL;
    if (is(first,"INSERT") || is(first,"UPDATE") || is(first,"DELETE") || is(first,"MERGE"))
        return SK_DML;
    if (is(first,"CREATE") || is(first,"ALTER") || is(first,"DROP") || is(first,"TRUNCATE"))
        return SK_DDL;
    if (is(first,"COMMIT") || is(first,"ROLLBACK") || is(first,"SAVEPOINT"))
        return SK_TRANSACTION;
    return SK_OTHER;
}

static SqlObject source(Token t) {
    static const struct { const char *name; SqlObject code; } names[]={
        {"DUAL",SO_DUAL}, {"DICTIONARY",SO_DICTIONARY}, {"DICT",SO_DICTIONARY},
        {"ALL_USERS",SO_DICTIONARY}, {"DBA_USERS",SO_DICTIONARY}, {"USER_USERS",SO_DICTIONARY},
        {"NLS_DATABASE_PARAMETERS",SO_NLS}, {"NLS_INSTANCE_PARAMETERS",SO_NLS},
        {"NLS_SESSION_PARAMETERS",SO_NLS}, {"V$NLS_PARAMETERS",SO_NLS}, {"V$NLS_VALID_VALUES",SO_NLS},
        {"V$VERSION",SO_V_VERSION}, {"V$INSTANCE",SO_V_INSTANCE}, {"V$DATABASE",SO_V_DATABASE},
        {"V$SESSION",SO_V_SESSION}, {"V$PARAMETER",SO_V_PARAMETER}, {"V$OPTION",SO_V_DYNAMIC},
        {"V$PROCESS",SO_V_DYNAMIC}, {"V$MYSTAT",SO_V_DYNAMIC}, {"V$TRANSACTION",SO_V_DYNAMIC},
        {"PRODUCT_COMPONENT_VERSION",SO_PRODUCT_VERSION}, {"GLOBAL_NAME",SO_GLOBAL_NAME},
        {"SESSION_PRIVS",SO_SESSION_INFO}, {"SESSION_ROLES",SO_SESSION_INFO}
    };
    for (size_t i=0;i<sizeof(names)/sizeof(*names);i++)
        if (is(t,names[i].name)) return names[i].code;

    // Match exact dictionary names. Prefixes alone can be user-defined.
    static const char *const suffix[]={
        "OBJECTS","TABLES","TAB_COLUMNS","TAB_COLS","VIEWS","SYNONYMS","SOURCE",
        "ARGUMENTS","PROCEDURES","ERRORS","CONSTRAINTS","INDEXES","TRIGGERS","TYPES"
    };
    size_t prefix;
    if (t.n>5 && is((Token){t.p,5},"USER_")) prefix=5;
    else if (t.n>4 && (is((Token){t.p,4},"ALL_") || is((Token){t.p,4},"DBA_"))) prefix=4;
    else return SO_OTHER;
    Token tail={t.p+prefix,t.n-prefix};
    for (size_t i=0;i<sizeof(suffix)/sizeof(*suffix);i++)
        if (is(tail,suffix[i])) return SO_DICTIONARY;
    return SO_OTHER;
}

static SqlFunction function(Token t,Token after) {
    // Require the expected call or package separator.
    if (is(after,".")) {
        if (is(t,"DBMS_APPLICATION_INFO")) return SF_DBMS_APPLICATION_INFO;
        if (is(t,"DBMS_SESSION")) return SF_DBMS_SESSION;
        if (is(t,"DBMS_UTILITY")) return SF_DBMS_UTILITY;
        if (is(t,"DBMS_OUTPUT")) return SF_DBMS_OUTPUT;
        return SF_NONE;
    }
    if (is(after,"(")) {
        if (is(t,"SYS_CONTEXT")) return SF_SYS_CONTEXT;
        if (is(t,"USERENV")) return SF_USERENV;
        if (is(t,"TO_CHAR")) return SF_TO_CHAR;
        if (is(t,"COUNT")) return SF_COUNT;
    }
    if (is(t,"USER")) return SF_USER;
    if (is(t,"UID")) return SF_UID;
    if (is(t,"SYSDATE")) return SF_SYSDATE;
    if (is(t,"SYSTIMESTAMP")) return SF_SYSTIMESTAMP;
    if (is(t,"CURRENT_DATE")) return SF_CURRENT_DATE;
    if (is(t,"CURRENT_TIMESTAMP")) return SF_CURRENT_TIMESTAMP;
    if (is(t,"DBTIMEZONE")) return SF_DBTIMEZONE;
    if (is(t,"SESSIONTIMEZONE")) return SF_SESSIONTIMEZONE;
    if (is(t,"ORA_DATABASE_NAME")) return SF_ORA_DATABASE_NAME;
    return SF_NONE;
}

SqlShape sql_shape(const char *text,size_t length) {
    if (!text || !length || length>65536) return (SqlShape){0};
    const char *p=text,*end=text+length;
    Token prev={0},t=next(&p,end),after=next(&p,end);
    SqlShape shape={.kind=kind(t,after)};
    while (t.n) {
        if ((is(prev,"FROM") || is(prev,"JOIN")) && !is(t,"(")) {
            SqlObject obj=source(t);
            if (is(after,".")) {
                const char *look=p;
                obj=is(t,"SYS") ? source(next(&look,end)) : SO_OTHER;
            }
            // Prefer a specific service view to an incidental DUAL or unknown source.
            if (!shape.obj || shape.obj==SO_OTHER || (shape.obj==SO_DUAL && obj!=SO_OTHER))
                shape.obj=obj;
        } else if (!is(prev,":") && !is(prev,".") && !is(prev,"AS") && !is(prev,"@")
                   && !is(after,"=>") && word(*t.p)) {
            SqlFunction f=function(t,after);
            bool wrapper=shape.func==SF_TO_CHAR || shape.func==SF_COUNT;
            if (!shape.func || (wrapper && f && f!=SF_TO_CHAR && f!=SF_COUNT)) shape.func=f;
        }
        prev=t;
        t=after;
        after=next(&p,end);
    }
    return shape;
}
