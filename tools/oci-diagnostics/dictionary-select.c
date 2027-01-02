// Match the portable client's dictionary subset, leaving the UTF-8 span
// untouched. The server still parses the SQL and returns the actual P.
#include "package-api-internal.h"
#include "dictionary-projections.h"
#include "sql-token.h"

static const struct {
    const char *user,*all,*order;
} views[]={
    [OBJECTS]={"USER_OBJECTS","ALL_OBJECTS","OBJECT_TYPE"},
    [SOURCE]={"USER_SOURCE","ALL_SOURCE","LINE"},
    [ERRORS]={"USER_ERRORS","ALL_ERRORS",NULL},
    [PROCEDURES]={"USER_PROCEDURES","ALL_PROCEDURES","PROCEDURE_NAME"},
    [ARGUMENTS]={"USER_ARGUMENTS","ALL_ARGUMENTS","POSITION"}
};

static Token next(const char **cursor,const char *end) {
    return scan_token(cursor,end,true);
}

// The trace scanner deliberately hides unterminated strings. For routing,
// require a closing quote after any escaped quote pairs.
static bool literal(Token t) {
    if (t.n<2 || t.p[0]!='\'' || t.p[t.n-1]!='\'') return false;
    for (size_t i=1;i<t.n-1;i++) {
        if (t.p[i]=='\'' && (++i==t.n-1 || t.p[i]!='\'')) return false;
    }
    return true;
}

int package_dictionary_select(const char *sql,uint32_t bytes,DictionaryDescription *out) {
    const char *p=sql,*end=sql+bytes;
    if (!is(next(&p,end),"SELECT")) return 0;
    Token names[MAX_FIELDS];
    unsigned count=0;
    Token t=next(&p,end);
    if (is(t,"*")) t=next(&p,end);
    else {
        for (;;) {
            if (!t.n || count==MAX_FIELDS) return 0;
            names[count++]=t;
            t=next(&p,end);
            if (!is(t,",")) break;
            t=next(&p,end);
        }
    }
    if (!is(t,"FROM")) return 0;
    t=next(&p,end);
    bool all=is(t,"SYS");
    if (all) {
        if (!is(next(&p,end),".")) return 0;
        t=next(&p,end);
    }
    unsigned kind=0;
    while (kind<sizeof(views)/sizeof(*views) && !is(t,all ? views[kind].all : views[kind].user))
        ++kind;
    if (kind==sizeof(views)/sizeof(*views)) return 0;

    // OBJECTS must name STATUS explicitly. The legacy view has three
    // columns and a different width for OBJECT_TYPE.
    if (!count && kind==OBJECTS) return 0;
    const DictionaryDescription *projection=&projections[kind];
    if (count && count!=projection->count) return 0;
    for (unsigned i=0;i<count;i++) {
        if (!is(names[i],all && !i ? "OWNER" : projection->columns[i].name)) return 0;
    }
    t=next(&p,end);
    if (is(t,"WHERE")) {
        Token field=next(&p,end);
        if (!((kind==SOURCE && (is(field,"TYPE") || is(field,"NAME"))) ||
              (kind==ARGUMENTS && is(field,"PACKAGE_NAME")))) return 0;
        if (!is(next(&p,end),"=") || !literal(next(&p,end))) return 0;
        t=next(&p,end);
    }
    if (is(t,"ORDER")) {
        if (!views[kind].order || !is(next(&p,end),"BY") ||
            !is(next(&p,end),views[kind].order)) return 0;
        t=next(&p,end);
    }
    if (is(t,";")) t=next(&p,end);
    if (t.n) return 0;
    *out=*projection;
    if (all) strcpy(out->columns[0].name,"OWNER");
    return 1;
}
