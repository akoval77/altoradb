// Synthetic lexical cases independent of the server's supported SQL subset.
#include "sql-shape.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define CHECK(sql,k,o,f) do { \
    SqlShape s=sql_shape(sql,sizeof(sql)-1); \
    assert(s.kind==SK_##k && s.obj==SO_##o && s.func==SF_##f); \
} while (0)

int main(void) {
    CHECK("",NONE,NONE,NONE);
    CHECK(" -- BEGIN\n /* select USER from DUAL",NONE,NONE,NONE);
    CHECK("/*+ from v$session */ -- user\rsElEct USeR from sys /*x*/ . dual",SELECT,DUAL,USER);
    CHECK("alter /*x*/ session set nls_date_format='USER'",ALTER_SESSION,NONE,NONE);
    CHECK("declare x date := SYSDATE; begin null; end;",PLSQL,NONE,SYSDATE);
    CHECK("begin :USER := sys_context /*x*/ ('USERENV', 'USER'); end;",PLSQL,NONE,SYS_CONTEXT);
    CHECK("call DBMS_APPLICATION_INFO.SET_MODULE(:USER,:2)",CALL,NONE,DBMS_APPLICATION_INFO);
    CHECK("delete from private_fixture",DML,OTHER,NONE);
    CHECK("alter table private_fixture",DDL,NONE,NONE);
    CHECK("rollback",TRANSACTION,NONE,NONE);
    CHECK("with x as (select count(*) from dual) select * from x",WITH,DUAL,COUNT);
    CHECK("unrecognized",OTHER,NONE,NONE);

    CHECK("select :from, :user, :sysdate, :\"UID\", :1, x.user, y as user from dual",SELECT,DUAL,NONE);
    CHECK("begin x(user => :user, sysdate => :sysdate); end;",PLSQL,NONE,NONE);
    CHECK("select 'a'' user from dual', \"UID\"\"SYSDATE\", N'SYSDATE' from \"DUAL\"",SELECT,OTHER,NONE);
    CHECK("select q'[x' USER from dual]',Q'{x' SYSDATE}',nq'<x' USER>',q'(x' UID)',"
          "q'!x' USER!' from sys.v$instance",SELECT,V_INSTANCE,NONE);
    CHECK("select q'[x' USER from dual",SELECT,NONE,NONE);
    CHECK("select 'SYS_CONTEXT(x) from dual",SELECT,NONE,NONE);
    CHECK("select \"USER from dual",SELECT,NONE,NONE);
    CHECK("select 1 /* from dual */ -- sysdate from dual",SELECT,NONE,NONE);
    CHECK("select sys_context, userid, uid#, $user from private_fixture.dual",SELECT,OTHER,NONE);
    CHECK("select sysdate$ from v$session_private",SELECT,OTHER,NONE);
    CHECK("select 1 from all_private_fixture",SELECT,OTHER,NONE);
    CHECK("select 1 from user_objects",SELECT,DICTIONARY,NONE);
    CHECK("select 1 from sys.dba_tab_columns",SELECT,DICTIONARY,NONE);
    CHECK("select 1 from nls_database_parameters",SELECT,NLS,NONE);
    CHECK("select 1 from dual join v$session on 1=1",SELECT,V_SESSION,NONE);
    CHECK("select to_char(sysdate) from dual",SELECT,DUAL,SYSDATE);
    CHECK("select uid, user, sysdate from dual",SELECT,DUAL,UID);
    CHECK("select userenv('LANG') from dual",SELECT,DUAL,USERENV);

    // Exact non-terminated span, including a token which ends at the last byte.
    char limit[65536];
    memset(limit,' ',sizeof(limit));
    memcpy(limit,"select ",7);
    memcpy(limit+sizeof(limit)-9,"from dual",9);
    assert(sql_shape(limit,sizeof(limit)).obj==SO_DUAL);
    assert(sql_shape(limit,sizeof(limit)-1).obj==SO_OTHER);
    assert(sql_shape(limit,sizeof(limit)+1).kind==SK_NONE);
    assert(sql_shape(NULL,1).kind==SK_NONE);
    puts("PASS SQL shape categories, opaque tokens and length bounds");
    return 0;
}
