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

static SqlRoutine routine(Token package,Token method) {
    static const struct { const char *package,*method; SqlRoutine code; } pairs[]={
#define PAIR(pkg,name) {#pkg,#name,SR_##pkg##_##name}
        PAIR(DBMS_OUTPUT,ENABLE), PAIR(DBMS_OUTPUT,DISABLE),
        PAIR(DBMS_OUTPUT,GET_LINE), PAIR(DBMS_OUTPUT,GET_LINES),
        PAIR(DBMS_APPLICATION_INFO,SET_MODULE), PAIR(DBMS_APPLICATION_INFO,SET_ACTION),
        PAIR(DBMS_APPLICATION_INFO,SET_CLIENT_INFO), PAIR(DBMS_SESSION,SET_IDENTIFIER),
        PAIR(DBMS_SESSION,CLEAR_IDENTIFIER), PAIR(DBMS_UTILITY,NAME_RESOLVE),
        PAIR(DBMS_SQL,PARSE), PAIR(DBMS_TRANSACTION,LOCAL_TRANSACTION_ID)
#undef PAIR
    };
    for (size_t i=0;i<sizeof(pairs)/sizeof(*pairs);i++)
        if (is(package,pairs[i].package) && is(method,pairs[i].method)) return pairs[i].code;
    return SR_NONE;
}

// Keep the original scanner's lookahead unchanged for kind, obj and func.
static Token pl_next(const char **p,const char *end) {
    Token t=next(p,end);
    if (*p<end && ((is(t,":") && (**p=='=' || **p=='"')) || (is(t,"N") && **p=='\''))) {
        if (**p=='=') ++*p;
        else *p=quoted(*p,end,false);
        t.n=*p-t.p;
    }
    return t;
}

static bool bind_token(Token t) {
    return t.n>1 && *t.p==':' && t.p[1]!='=';
}

static bool identifier(Token t) {
    if (!t.n || upper(*t.p)<'A' || upper(*t.p)>'Z') return false;
    return !memchr(t.p,'\'',t.n);
}

static bool constant(Token t) {
    if (!t.n || *t.p=='"') return false;
    if (is(t,"NULL") || is(t,"TRUE") || is(t,"FALSE")) return true;
    if (*t.p=='\'' || (t.n>1 && t.p[1]=='\'') || (t.n>2 && t.p[2]=='\'')) return true;
    for (size_t i=0;i<t.n;i++)
        if (t.p[i]<'0' || t.p[i]>'9') return false;
    return true;
}

// Inspect one expression or standalone call up to the first statement boundary.
static void expression(SqlShape *s,const char *p,const char *end,bool rhs) {
    Token first=pl_next(&p,end),after=pl_next(&p,end);
    if (rhs) {
        s->features|=RHS_UNKNOWN;
        if (!first.n) return;
        if (bind_token(first) || constant(first)) {
            s->features=(s->features&~7u) |
                (after.n ? RHS_OTHER : bind_token(first) ? RHS_BIND : RHS_CONSTANT);
            return;
        }
    }
    if (!identifier(first)) return;
    Token package={0},name=first;
    unsigned parts=1;
    while (is(after,".")) {
        if (++parts>3) return;
        package=name;
        name=pl_next(&p,end);
        if (!identifier(name)) return;
        after=pl_next(&p,end);
    }
    bool parens=is(after,"(");
    if (after.n && !parens) {
        if (rhs) s->features=(s->features&~7u)|RHS_OTHER;
        else if (!is(after,"=>")) s->action=SA_OTHER;
        return;
    }
    unsigned args=0;
    if (parens) {
        unsigned depth=1;
        while (depth) {
            Token t=pl_next(&p,end);
            if (!t.n) return;
            if (is(t,")")) --depth;
            else if (is(t,"(")) ++depth;
            else if (depth==1 && is(t,",") && args<3) ++args;
            if (depth && !args) args=1;
        }
        if (pl_next(&p,end).n) {
            if (rhs) s->features=(s->features&~7u)|RHS_OTHER;
            return;
        }
    }
    bool sys=parts==3 && is(first,"SYS");
    SqlRoutine code=parts==2 || sys ? routine(package,name) : SR_NONE;
    bool builtin=parts==1 && function(first,after)!=SF_NONE;
    if (rhs) {
        // An unrecognised bare name may equally be a variable.
        if (!parens && !builtin && !code) return;
        s->features=(s->features&~7u)|(builtin ? RHS_BUILTIN : RHS_CALL);
    } else s->action=SA_CALL;
    s->routine=code;
    s->features|=(parts==1 ? SQ_SIMPLE : sys ? SQ_SYS : SQ_QUALIFIED)<<SQL_QUAL_SHIFT;
    s->features|=args<<SQL_ARGS_SHIFT;
}

static void plsql(SqlShape *s,const char *p,const char *end) {
    Token t=pl_next(&p,end);
    s->block=is(t,"BEGIN") ? SBL_BEGIN : SBL_DECLARE;
    s->action=SA_UNKNOWN;
    while (!is(t,"BEGIN")) {
        // The first BEGIN inside a local subprogram does not start the outer body.
        if (!t.n || is(t,"PROCEDURE") || is(t,"FUNCTION")) return;
        t=pl_next(&p,end);
    }
    const char *start=p;
    Token first=pl_next(&p,end);
    if (!first.n || is(first,"END") || is(first,"EXCEPTION")) return;
    if (is(first,"IF") || is(first,"CASE") || is(first,"FOR") || is(first,"WHILE")
        || is(first,"LOOP") || is(first,"BEGIN") || is(first,"DECLARE")
        || is(first,"RETURN") || is(first,"RAISE") || is(first,"GOTO")) {
        s->action=SA_CONTROL;
        return;
    }
    const char *look=p;
    Token second=pl_next(&look,end);
    bool into=false;
    unsigned depth=0;
    for (t=first;!is(t,";");t=pl_next(&p,end)) {
        if (!t.n || is(t,"END")) return;
        if (is(t,"(")) ++depth;
        if (is(t,")")) {
            if (!depth) return;
            --depth;
        }
        if (!depth && is(t,"INTO")) into=true;
    }
    if (depth) return;
    Token following=pl_next(&p,end);
    if (following.n && !is(following,"END") && !is(following,"EXCEPTION"))
        s->features|=SQL_MULTIPLE;
    if (is(first,"NULL") && is(second,";")) s->action=SA_NULL;
    else if (is(first,"SELECT")) s->action=into ? SA_SELECT_INTO : SA_OTHER;
    else if (is(second,":=") && (bind_token(first) || identifier(first) || *first.p=='"')) {
        s->action=bind_token(first) ? SA_BIND_ASSIGN : SA_LOCAL_ASSIGN;
        expression(s,look,t.p,true);
    } else if (is(first,"EXECUTE") || is(first,"COMMIT") || is(first,"ROLLBACK")
               || is(first,"OPEN") || is(first,"CLOSE") || is(first,"FETCH"))
        s->action=SA_OTHER;
    else expression(s,start,t.p,false);
}

SqlShape sql_shape(const char *text,size_t length) {
    if (!text || !length || length>65536) return (SqlShape){0};
    const char *p=text,*end=text+length;
    Token prev={0},t=next(&p,end),after=next(&p,end);
    SqlShape shape={.kind=kind(t,after)};
    if (shape.kind==SK_DDL && is(after,"TABLE")) {
        if (is(t,"CREATE")) shape.direct=SD_CREATE_TABLE;
        else if (is(t,"DROP")) shape.direct=SD_DROP_TABLE;
    } else if (shape.kind==SK_TRANSACTION) {
        if (is(t,"COMMIT")) shape.direct=SD_COMMIT;
        else if (is(t,"ROLLBACK")) shape.direct=SD_ROLLBACK;
        else if (is(t,"SAVEPOINT")) shape.direct=SD_SAVEPOINT;
    }
    if (shape.kind==SK_PLSQL) plsql(&shape,text,end);
    unsigned depth=0;
    while (t.n) {
        if (shape.block) {
            if (shape.binds<3 && (bind_token(t) || (is(t,":") && after.n && *after.p=='"')))
                ++shape.binds;
            if (is(t,"(")) ++depth;
            if (depth && is(t,")")) --depth;
            if (depth && is(t,"=>")) shape.features|=SQL_NAMED;
            if (is(t,"EXCEPTION") && is(after,"WHEN")) shape.features|=SQL_HANDLER;
        }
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

// Route only the header. The server parses the complete, unmodified statement.
uint8_t sql_package_part_v12(const char *text,size_t length) {
    if (!text || !length || length>65536) return 0;
    const char *p=text,*end=text+length;
    Token command=next(&p,end),target=next(&p,end);
    if (is(command,"CREATE")) {
        if (is(target,"OR")) {
            if (!is(next(&p,end),"REPLACE")) return 0;
            target=next(&p,end);
        }
        if (!is(target,"PACKAGE")) return 0;
        Token name=pl_next(&p,end);
        if (!identifier(name)) return 0;
        if (!is(name,"BODY")) return 1;
        Token after=pl_next(&p,end);
        if (is(after,".")) return 1; // BODY.p names a schema.
        return identifier(after) ? 2 : 0;
    }
    if (!is(command,"ALTER") || !is(target,"PACKAGE")) return 0;
    if (!identifier(pl_next(&p,end))) return 0;
    Token action=next(&p,end);
    if (is(action,".")) {
        if (!identifier(pl_next(&p,end))) return 0;
        action=next(&p,end);
    }
    if (!is(action,"COMPILE")) return 0;
    Token part=next(&p,end);
    if (is(part,"SPECIFICATION")) return 1;
    return is(part,"BODY") ? 2 : 0;
}
