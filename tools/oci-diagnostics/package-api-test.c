#include "package-api-internal.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    uint64_t id;
    BlockSession blocks;
    unsigned exchanges,closes;
    const char *transaction;
    uint32_t response_bytes;
    PackageStatus response;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    peer->exchanges++;
    if (peer->transaction) {
        assert(op=='T' && !capacity && size==strlen(peer->transaction));
        assert(!memcmp(request,peer->transaction,size));
        *length=peer->response_bytes;
        return peer->response;
    }
    static const char ddl[]="alter package p compile body";
    assert(op=='G' && size==sizeof(ddl)-1 && !memcmp(request,ddl,size));
    assert(capacity>=2);
    *length=2;
    reply[0]=PACKAGE_BODY;
    reply[1]=0;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    peer->id=0;
    peer->closes++;
}

static PackageSession *open_peer(Peer *peer,PackageProfile profile) {
    PackageSession *session=NULL;
    *peer=(Peer){.id=17,.blocks={peer,&peer->id,"",NULL,NULL}};
    PackageWire wire={peer,exchange,close_channel,&peer->blocks};
    assert(package_session_adopt(&session,&wire,0,close_channel)==PACKAGE_INPUT && !session);
    assert(package_session_adopt(&session,&wire,profile,close_channel)==PACKAGE_OK);
    assert(package_session_adopt(&session,&wire,profile,close_channel)==PACKAGE_INPUT);
    return session;
}

static struct {
    PackageCommand *command;
    const char *sql;
    uint32_t length;
    unsigned calls;
} expected;

static PackageStatus accept_sql(PackageCommand *command,const char *sql,uint32_t length) {
    expected.calls++;
    assert(command==expected.command && length==expected.length);
    assert(!memcmp(sql,expected.sql,length));
    return PACKAGE_OK;
}

static void good(PackageCommand *command,const void *text,size_t bytes,
                 const char *utf8,uint32_t length) {
    expected.command=command;
    expected.sql=utf8;
    expected.length=length;
    expected.calls=0;
    assert(package_command_sql(command,text,bytes,accept_sql)==PACKAGE_OK);
    assert(expected.calls==1);
}

static void bad(PackageCommand *command,const void *text,size_t bytes) {
    expected.calls=0;
    assert(package_command_sql(command,text,bytes,accept_sql)==PACKAGE_INPUT);
    assert(!expected.calls);
}

static void boundaries(PackageCommand *command,unsigned unit) {
    static uint8_t input[2*65537];
    static char utf8[65536];
    memset(input,0,sizeof(input));
    memset(utf8,'a',sizeof(utf8));
    for (size_t i=0;i<=65536;i++) input[i*unit]='a';
    good(command,input,65536*unit,utf8,sizeof(utf8));
    bad(command,input,65537*unit);

    // The same limits after expansion, with fewer than 65536 input units.
    input[65534*unit]=unit==1 ? 0xb8 : 0x51;
    if (unit==2) input[65534*unit+1]=4;
    memcpy(utf8+65534,"\xd1\x91",2);
    good(command,input,65535*unit,utf8,sizeof(utf8));
    bad(command,input,65536*unit);
}

static PackageSession *login(PackageEnvironment *environment,Peer *peer) {
    *peer=(Peer){.id=17,.blocks={peer,&peer->id,"",NULL,NULL}};
    PackageWire wire={peer,exchange,close_channel,&peer->blocks};
    PackageSession *session=NULL;
    assert(package_environment_adopt(environment,&session,&wire,close_channel)==PACKAGE_OK);
    return session;
}

static void environments(void) {
    PackageEnvironment *env=NULL,*other=NULL;
    assert(package_environment_create(&env,0,300,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&env,3456,0,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&env,3456,300,0)==PACKAGE_INPUT && !env);
    assert(package_environment_create(&env,3456,300,PACKAGE_CP1251)==PACKAGE_OK);
    assert(package_environment_create(&env,3456,300,PACKAGE_CP1251)==PACKAGE_INPUT);
    assert(package_environment_create(&other,3456,300,PACKAGE_UTF16LE)==PACKAGE_OK);
    PackageCommand *first=NULL,*pending=NULL,*fixed=NULL,*wide=NULL;
    assert(package_environment_command(env,&first)==PACKAGE_OK);
    assert(package_environment_command(env,&pending)==PACKAGE_OK);
    assert(package_environment_command(other,&first)==PACKAGE_INPUT);
    assert(package_environment_command(other,&wide)==PACKAGE_OK);
    static const char ddl[]="alter package p compile body";
    const size_t n=sizeof(ddl)-1;
    uint8_t units[2*(sizeof(ddl)-1)]={0};
    for (size_t i=0;i<n;i++) units[2*i]=(uint8_t)ddl[i];
    Peer a,b,c,d;
    PackageSession *foreign=login(other,&d);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_INPUT);
    assert(package_command_prepare(wide,ddl,n)==PACKAGE_INPUT);
    assert(package_command_prepare(wide,units,sizeof(units))==PACKAGE_OK);

    PackageSession *one=login(env,&a);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_OK);
    assert(package_command_create(one,&fixed)==PACKAGE_OK);
    assert(package_command_prepare(fixed,ddl,n)==PACKAGE_OK);
    PackageSession *two=login(env,&b);
    assert(package_command_execute(first,two,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(first,foreign,1,0)==PACKAGE_INPUT);
    assert(package_command_execute(first,one,1,0)==PACKAGE_OK);
    assert(package_command_execute(wide,foreign,1,0)==PACKAGE_OK);
    assert(a.exchanges==1 && !b.exchanges && d.exchanges==1);

    // Both environments have the same port and all logins the same ID.
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(package_command_part(pending)==PACKAGE_BODY);
    assert(package_environment_end(env,&foreign)==PACKAGE_INPUT && foreign);
    assert(package_environment_end(other,&foreign)==PACKAGE_OK && !foreign);
    assert(package_command_kind(wide)==PACKAGE_NONE && d.closes==1);
    assert(package_command_kind(pending)==PACKAGE_DDL);
    assert(package_command_execute(pending,one,0,0)==PACKAGE_INPUT);
    PackageSession *three=login(env,&c);
    assert(package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    package_session_close(&three);
    assert(!three && c.closes==1 && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_kind(first)==PACKAGE_DDL && package_command_kind(fixed)==PACKAGE_DDL);

    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(package_environment_end(env,&one)==PACKAGE_OK && !one);
    assert(a.closes==1 && package_command_kind(first)==PACKAGE_NONE);
    assert(package_command_kind(fixed)==PACKAGE_NONE && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_OK); // only B
    assert(package_command_execute(first,two,1,0)==PACKAGE_OK);
    assert(b.exchanges==1);
    one=login(env,&a); // even reusing the same wire context cannot revive a handle
    assert(package_command_execute(first,one,1,0)==PACKAGE_INPUT);
    assert(package_command_prepare(fixed,ddl,n)==PACKAGE_INPUT);
    assert(package_command_execute(fixed,one,1,0)==PACKAGE_INPUT);
    assert(package_command_prepare(pending,ddl,n)==PACKAGE_OK);
    assert(!a.exchanges && b.exchanges==1);
    package_environment_close(&env);
    assert(!env && a.closes==1 && b.closes==1);
    assert(package_command_kind(first)==PACKAGE_NONE && package_command_kind(pending)==PACKAGE_NONE);
    assert(package_command_prepare(first,ddl,n)==PACKAGE_INPUT);
    package_environment_close(&env);
    assert(package_command_free(&first)==PACKAGE_OK);
    assert(package_command_free(&fixed)==PACKAGE_OK);
    assert(package_command_free(&pending)==PACKAGE_OK);
    assert(package_command_free(&wide)==PACKAGE_OK);
    package_environment_close(&other);
}

static void no_transaction(PackageSession *session) {
    PackageTxResult results[]={
        package_session_commit(session),
        package_session_rollback(session),
        package_session_savepoint(session,"X",1),
        package_session_rollback_to(session,"X",1)
    };
    for (size_t i=0;i<sizeof(results)/sizeof(results[0]);i++) {
        assert(results[i].status==PACKAGE_INPUT && !results[i].code[0] && !results[i].uncertain);
    }
}

static void transactions(void) {
    no_transaction(NULL);
    Peer peer;
    PackageSession *s=open_peer(&peer,PACKAGE_CP1251);
    PackageCommand *ddl=NULL;
    assert(package_command_create(s,&ddl)==PACKAGE_OK);
    static const char sql[]="alter package p compile body";
    assert(package_command_prepare(ddl,sql,sizeof(sql)-1)==PACKAGE_OK);
    assert(package_command_execute(ddl,s,1,0)==PACKAGE_OK);
    assert(package_command_result(ddl).part==PACKAGE_BODY);
    peer.transaction="commit";
    peer.response=PACKAGE_REJECTED;
    peer.blocks.error="JOURNAL_SYNC_FAILED";
    PackageTxResult failed=package_session_commit(s);
    assert(failed.status==PACKAGE_REJECTED && failed.uncertain);
    assert(!strcmp(failed.code,"JOURNAL_SYNC_FAILED"));
    assert(package_command_result(ddl).part==PACKAGE_BODY);
    assert(peer.exchanges==2 && !peer.closes);
    package_session_close(&s);
    assert(package_command_free(&ddl)==PACKAGE_OK);

    s=open_peer(&peer,PACKAGE_UTF16LE);
    peer.transaction="rollback";
    // A faulty transport reports success with data despite zero capacity.
    peer.response_bytes=1;
    PackageTxResult malformed=package_session_rollback(s);
    assert(malformed.status==PACKAGE_PROTOCOL && malformed.uncertain && !malformed.code[0]);
    no_transaction(s);
    assert(peer.exchanges==1 && peer.closes==1);
    package_session_close(&s);

    s=open_peer(&peer,PACKAGE_CP1251);
    peer.id=0;
    no_transaction(s);
    assert(!peer.exchanges);
    package_session_close(&s);
}

int main(void) {
    transactions();
    environments();
    Peer first,second;
    PackageSession *cp=open_peer(&first,PACKAGE_CP1251);
    PackageSession *wide=open_peer(&second,PACKAGE_UTF16LE);
    PackageCommand *a=NULL,*b=NULL,*c=NULL;
    assert(package_command_create(cp,&a)==PACKAGE_OK);
    assert(package_command_create(wide,&b)==PACKAGE_OK);
    assert(package_command_create(wide,&a)==PACKAGE_INPUT);
    assert(package_command_create(cp,&c)==PACKAGE_OK && c!=a);

    static const char text[]="  /* \xd1\x91\xd0\xb6 */\r\n begin null; end;  ";
    static const char narrow[]="  /* \xb8\xe6 */\r\n begin null; end;  ";
    static const uint8_t units[]={
        ' ',0,' ',0,'/',0,'*',0,' ',0,0x51,4,0x36,4,' ',0,'*',0,'/',0,13,0,10,0,
        ' ',0,'b',0,'e',0,'g',0,'i',0,'n',0,' ',0,'n',0,'u',0,'l',0,'l',0,
        ';',0,' ',0,'e',0,'n',0,'d',0,';',0,' ',0,' ',0
    };
    good(a,narrow,sizeof(narrow)-1,text,sizeof(text)-1);
    good(b,units,sizeof(units),text,sizeof(text)-1);
    good(b,(uint8_t[]){0x3d,0xd8,0,0xde},4,"\xf0\x9f\x98\x80",4);
    good(c,narrow,sizeof(narrow)-1,text,sizeof(text)-1);
    bad(NULL,narrow,sizeof(narrow)-1);
    bad(a,NULL,1);
    bad(a,narrow,SIZE_MAX);
    bad(a,narrow,0);
    bad(a,narrow,sizeof(narrow));
    bad(a,"x\0y",3);
    bad(a,"x\x98",2);
    bad(b,units,0);
    bad(b,units,sizeof(units)-1);
    bad(b,(uint8_t[]){'x',0,0,0,'y',0},6);
    bad(b,(uint8_t[]){0x3d,0xd8},2);
    bad(b,(uint8_t[]){0,0xde},2);
    bad(b,(uint8_t[]){0x3d,0xd8,'x',0},4);
    boundaries(a,1);
    boundaries(b,2);

    assert(package_command_free(&a)==PACKAGE_OK && !a);
    package_session_close(&cp);
    assert(!cp && first.closes==1 && !first.exchanges);
    bad(c,narrow,sizeof(narrow)-1);
    assert(package_command_free(&c)==PACKAGE_OK && !c);
    good(b,units,sizeof(units),text,sizeof(text)-1);
    second.id=0;
    bad(b,units,sizeof(units));
    assert(package_command_create(wide,&a)==PACKAGE_INPUT && !a);
    package_session_close(&wide);
    package_session_close(&wide);
    assert(second.closes==1 && !second.exchanges);
    assert(package_command_free(&b)==PACKAGE_OK && !b);
    puts("PASS API SQL profiles and session lifetime");
    return 0;
}
