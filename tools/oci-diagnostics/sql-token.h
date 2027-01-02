#ifndef ALTORA_SQL_TOKEN_H
#define ALTORA_SQL_TOKEN_H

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

static Token scan_token(const char **cursor,const char *end,bool strict) {
    const char *p=*cursor;
    while (p<end) {
        if (space(*p)) ++p;
        else if (end-p>=2 && p[0]=='-' && p[1]=='-') {
            p+=2;
            while (p<end && *p!='\r' && *p!='\n') ++p;
        } else if (end-p>=2 && p[0]=='/' && p[1]=='*') {
            p+=2;
            while (end-p>=2 && !(p[0]=='*' && p[1]=='/')) ++p;
            // Traces historically ignore an unterminated trailing comment.
            // Routing a dictionary SELECT must reject it instead.
            if (strict && end-p<2) {
                *cursor=end;
                return (Token){"/*",2};
            }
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

#endif
