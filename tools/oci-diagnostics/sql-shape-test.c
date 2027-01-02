// Synthetic lexical cases independent of the server's supported SQL subset.
#include "sql-shape.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define CHECK(sql,k,o,f) do { \
    SqlShape s=sql_shape(sql,sizeof(sql)-1); \
    assert(s.kind==SK_##k && s.obj==SO_##o && s.func==SF_##f); \
} while (0)

#define PL(sql,b,a,r,n,f) do { \
    SqlShape s=sql_shape(sql,sizeof(sql)-1); \
    assert(s.block==SBL_##b && s.action==SA_##a && s.routine==SR_##r); \
    assert(s.binds==(n) && s.features==(f)); \
} while (0)
#define QUAL(q) (SQ_##q<<SQL_QUAL_SHIFT)
#define ARGS(n) ((n)<<SQL_ARGS_SHIFT)

static void plsql_cases(void) {
    PL("select :x from dual",NONE,NONE,NONE,0,0);
    PL("declare x date := SYSDATE; begin null; end;",DECLARE,NULL,NONE,0,0);
    PL("declare procedure f is begin null; end; begin f; end;",DECLARE,UNKNOWN,NONE,0,0);
    PL("begin :user := user; end;",BEGIN,BIND_ASSIGN,NONE,1,RHS_BUILTIN|QUAL(SIMPLE));
    PL("begin :1 := :\"USER\"; end;",BEGIN,BIND_ASSIGN,NONE,2,RHS_BIND);
    PL("begin x := N':a => ;'; end;",BEGIN,LOCAL_ASSIGN,NONE,0,RHS_CONSTANT);
    PL("begin y := \"a'b\"; end;",BEGIN,LOCAL_ASSIGN,NONE,0,RHS_UNKNOWN);
    PL("begin y := 123; end;",BEGIN,LOCAL_ASSIGN,NONE,0,RHS_CONSTANT);
    PL("begin x := :a + 1; end;",BEGIN,LOCAL_ASSIGN,NONE,1,RHS_OTHER);
    PL("begin :a => :b; end;",BEGIN,UNKNOWN,NONE,2,0);
    PL("begin select USER into :v from dual; end;",BEGIN,SELECT_INTO,NONE,1,0);
    PL("begin if :x then null; end if; end;",BEGIN,CONTROL,NONE,1,0);
    PL("begin execute immediate q'[alter session set x=':a'; DBMS_SQL.PARSE(:b);]'; end;",
       BEGIN,OTHER,NONE,0,0);
    PL("begin :v := q'[DBMS_OUTPUT.ENABLE(:x); =>]'; end;",
       BEGIN,BIND_ASSIGN,NONE,1,RHS_CONSTANT);
    PL("begin :v := q'[DBMS_OUTPUT.ENABLE(:x); =>; end;",BEGIN,UNKNOWN,NONE,1,0);
    PL("begin \"DBMS_OUTPUT\".ENABLE(:a); end;",BEGIN,UNKNOWN,NONE,1,0);
    PL("begin dbms_output.\"ENABLE\"(:a); end;",BEGIN,UNKNOWN,NONE,1,0);
    PL("begin a.dbms_output.enable(:x); end;",BEGIN,CALL,NONE,1,QUAL(QUALIFIED)|ARGS(1));
    PL("begin sys.dbms_output.enable_extra(:x); end;",BEGIN,CALL,NONE,1,QUAL(SYS)|ARGS(1));
    PL("begin dbms_output.enable(:x); end;",BEGIN,CALL,DBMS_OUTPUT_ENABLE,1,QUAL(QUALIFIED)|ARGS(1));
    PL("begin sys /*x*/ . dbms_output.disable; end;",BEGIN,CALL,DBMS_OUTPUT_DISABLE,0,QUAL(SYS));
    PL("begin dbms_output.get_line(:x,:y); end;",BEGIN,CALL,DBMS_OUTPUT_GET_LINE,2,QUAL(QUALIFIED)|ARGS(2));
    PL("begin dbms_output.get_lines(:x,:y); end;",BEGIN,CALL,DBMS_OUTPUT_GET_LINES,2,QUAL(QUALIFIED)|ARGS(2));
    PL("begin dbms_application_info.set_module(:x,:y); end;",
       BEGIN,CALL,DBMS_APPLICATION_INFO_SET_MODULE,2,QUAL(QUALIFIED)|ARGS(2));
    PL("begin dbms_application_info.set_action(:x); end;",
       BEGIN,CALL,DBMS_APPLICATION_INFO_SET_ACTION,1,QUAL(QUALIFIED)|ARGS(1));
    PL("begin dbms_application_info.set_client_info(:x); end;",
       BEGIN,CALL,DBMS_APPLICATION_INFO_SET_CLIENT_INFO,1,QUAL(QUALIFIED)|ARGS(1));
    PL("begin dbms_session.set_identifier(USER); end;",
       BEGIN,CALL,DBMS_SESSION_SET_IDENTIFIER,0,QUAL(QUALIFIED)|ARGS(1));
    PL("begin dbms_session.clear_identifier(); end;",
       BEGIN,CALL,DBMS_SESSION_CLEAR_IDENTIFIER,0,QUAL(QUALIFIED));
    PL("begin dbms_utility.name_resolve(:1,:2,:3,:4); end;",
       BEGIN,CALL,DBMS_UTILITY_NAME_RESOLVE,3,QUAL(QUALIFIED)|ARGS(3));
    PL("begin SYS.dbms_sql.parse(:x, q'!;:x=>!', :y); end;",
       BEGIN,CALL,DBMS_SQL_PARSE,2,QUAL(SYS)|ARGS(3));
    PL("declare x varchar2(9) := user; begin :ret := sys.dbms_transaction.local_transaction_id; end;",
       DECLARE,BIND_ASSIGN,DBMS_TRANSACTION_LOCAL_TRANSACTION_ID,1,RHS_CALL|QUAL(SYS));
    PL("begin :ret := dbms_transaction.local_transaction_id(false); end;",
       BEGIN,BIND_ASSIGN,DBMS_TRANSACTION_LOCAL_TRANSACTION_ID,1,RHS_CALL|QUAL(QUALIFIED)|ARGS(1));
    PL("begin f(a=>g(1,2),b=>:xx); null; exception when others then null; end;",
       BEGIN,CALL,NONE,1,QUAL(SIMPLE)|ARGS(2)|SQL_NAMED|SQL_MULTIPLE|SQL_HANDLER);
    PL("begin other(foo=>h(3,4),bar=>:yy); null; exception when others then null; end;",
       BEGIN,CALL,NONE,1,QUAL(SIMPLE)|ARGS(2)|SQL_NAMED|SQL_MULTIPLE|SQL_HANDLER);
    PL("begin null; -- dbms_sql.parse(:x)\n exception when others then null; end;",
       BEGIN,NULL,NONE,0,SQL_HANDLER);
}

static void package_cases(void) {
#define PART(sql,n) assert(sql_package_part_v12(sql,sizeof(sql)-1)==(n))
    PART("create package p as procedure f; procedure g; end;",1);
    PART("/* create package body */ CrEaTe or -- skip\n RePlace package Body /* schema */ .p as",1);
    PART("create package body body.p as procedure f is begin null; end; end;",2);
    PART("create or replace package /* . */ BoDy p as x varchar2 := q'[; BODY.]'; end;",2);
    PART("alter package p compile specification",1);
    PART("alter package p compile body;",2);
    PART("ALTER PACKAGE body /* schema */ . p COMPILE -- body\n SPECIFICATION;",1);
    PART("alter package a.p /* specification */ compile bOdY",2);
    PART("alter package p compile",0);
    PART("alter package p compile 'BODY'",0);
    PART("alter package p compile bodyguard",0);
    PART("alter package q'[p]' compile body",0);
    PART("alter package a.b.c compile body",0);
    PART("alter package p /* compile body",0);
    PART("create or package body p",0);
    PART("create package_name body p",0);
    PART("create package 'BODY' p",0);
    PART("create table t (x number)",0);
    PART("commit",0);
    PART("drop package p",0);
    PART("select 'alter package p compile body' from dual",0);
    PART("begin execute immediate q'[create package body p]'; end;",0);
    PART("-- create package body p\n /* alter package p compile body */",0);
#undef PART
    assert(!sql_package_part_v12(NULL,1));
    assert(!sql_package_part_v12("",0));
    assert(!sql_package_part_v12("create package p",65537));
    const char sql[]="alter package p compile bodyguard";
    assert(sql_package_part_v12(sql,sizeof("alter package p compile body")-1)==2);
    SqlShape shape=sql_shape(sql,sizeof("alter package p compile body")-1);
    assert(shape.kind==SK_DDL && shape.direct==SD_NONE);
    assert(sql_shape("create table t",14).direct==SD_CREATE_TABLE);
    assert(sql_shape("commit",6).direct==SD_COMMIT);
}

int main(void) {
    package_cases();
    plsql_cases();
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
