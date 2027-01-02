#include "package-wire.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

// Synthetic H payload after the transport has removed the success status.
static const uint8_t valid[]={
    12, 0xff,0x0f,0,0,
    1,2,3,4,5,6,7,0x88, 0x34,0xab,
    0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,0xff
};

typedef struct {
    const uint8_t *payload;
    uint32_t length;
    PackageStatus status;
    unsigned calls,closes;
    const char *sql;
    uint32_t bytes;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    assert(!peer->calls && !peer->closes);
    peer->calls++;
    if (peer->sql) {
        assert(op=='G' && size==peer->bytes && !memcmp(request,peer->sql,size));
        assert(capacity==50);
    } else {
        assert(op=='H' && size==1 && request[0]==12);
        assert(capacity==31);
    }
    // Simulate even a faulty transport reporting more bytes than it wrote.
    memcpy(reply,peer->payload,peer->length<capacity ? peer->length : capacity);
    *length=peer->length;
    return peer->status;
}

static void close_channel(void *context) {
    Peer *peer=context;
    assert(peer->calls==1 && !peer->closes);
    peer->closes++;
}

static void check(const uint8_t *payload,uint32_t length,PackageStatus status,
                  PackageStatus expected) {
    Peer peer={.payload=payload,.length=length,.status=status};
    PackageWire wire={&peer,exchange,close_channel,NULL};
    PackageHello hello;
    memset(&hello,0xa5,sizeof(hello));
    PackageStatus result=package_hello(&wire,&hello);
    assert(result==expected && peer.calls==1);
    if (expected==PACKAGE_OK) {
        assert(!peer.closes);
        assert(hello.session==UINT64_C(0x8807060504030201) && hello.port==0xab34);
        assert(!memcmp(hello.secret,payload+15,16));
        package_forget(&hello);
    } else {
        assert(peer.closes==1);
    }
    assert(!hello.session && !hello.port);
    assert(!memcmp(hello.secret,(uint8_t[16]){0},16));
}

static void invalid_arguments(void) {
    Peer peer={.payload=valid,.length=31,.status=PACKAGE_OK};
    PackageWire wire={&peer,exchange,close_channel,NULL};
    PackageHello hello;
    memset(&hello,0xa5,sizeof(hello));
    assert(package_hello(&wire,NULL)==PACKAGE_INPUT);
    assert(package_hello(NULL,&hello)==PACKAGE_INPUT);
    wire.close=NULL;
    assert(package_hello(&wire,&hello)==PACKAGE_INPUT);
    wire.close=close_channel;
    wire.exchange=NULL;
    assert(package_hello(&wire,&hello)==PACKAGE_INPUT);
    assert(!peer.calls && !peer.closes);
    assert(!hello.session && !hello.port);
    assert(!memcmp(hello.secret,(uint8_t[16]){0},16));
}

static void hello_cases(void) {
    invalid_arguments();
    check(valid,31,PACKAGE_OK,PACKAGE_OK);
    uint8_t reply[sizeof(valid)];
    memcpy(reply,valid,sizeof(reply));
    memset(reply+15,0,16); // Opaque bytes need not be nonzero.
    check(reply,31,PACKAGE_OK,PACKAGE_OK);

    for (uint32_t n=0;n<31;n++) check(valid,n,PACKAGE_OK,PACKAGE_PROTOCOL);
    check(valid,32,PACKAGE_OK,PACKAGE_PROTOCOL);
    check(valid,UINT32_MAX,PACKAGE_OK,PACKAGE_PROTOCOL);
    for (unsigned version=11;version<=13;version+=2) {
        reply[0]=(uint8_t)version;
        check(reply,31,PACKAGE_OK,PACKAGE_PROTOCOL);
    }
    // Flip each required and each reserved feature bit independently.
    for (unsigned bit=0;bit<32;bit++) {
        memcpy(reply,valid,sizeof(reply));
        reply[1+bit/8]^=(uint8_t)(1u<<(bit%8));
        check(reply,31,PACKAGE_OK,PACKAGE_PROTOCOL);
    }
    memcpy(reply,valid,sizeof(reply));
    memset(reply+5,0,8);
    check(reply,31,PACKAGE_OK,PACKAGE_PROTOCOL);
    memcpy(reply,valid,sizeof(reply));
    memset(reply+13,0,2);
    check(reply,31,PACKAGE_OK,PACKAGE_PROTOCOL);

    check(valid,0,PACKAGE_BAD_VERSION,PACKAGE_BAD_VERSION);
    check(valid,0,PACKAGE_REJECTED,PACKAGE_REJECTED);
    check(valid,29,PACKAGE_TRANSPORT,PACKAGE_TRANSPORT);
    check(valid,31,PACKAGE_PROTOCOL,PACKAGE_PROTOCOL);
    puts("PASS package H v12");
}

static const char compile[]="alter package p compile body";
static const uint8_t body[]={2,0};
static const uint8_t warning[]={2,1, 9,0,0,0, 14,0,0,0,
                                'U','N','K','N','O','W','N','_','N','A','M','E'};

static PackageResult ddl(const char *sql,uint32_t size,uint8_t part,
                         const uint8_t *payload,uint32_t length,
                         PackageStatus server,PackageStatus expected) {
    Peer peer={.payload=payload,.length=length,.status=server,.sql=sql,.bytes=size};
    PackageWire wire={&peer,exchange,close_channel,NULL};
    PackageResult result;
    memset(&result,0xa5,sizeof(result)); // No diagnostic may survive a new call.
    PackageStatus status=package_ddl(&wire,sql,size,part,&result);
    assert(status==expected);
    assert(peer.calls==(expected!=PACKAGE_INPUT));
    assert(peer.closes==(expected==PACKAGE_PROTOCOL || expected==PACKAGE_TRANSPORT));
    if (status==PACKAGE_OK) {
        assert(result.part==part && result.invalid==payload[1]);
    } else {
        assert(!result.part && !result.invalid);
    }
    if (!result.invalid) {
        assert(!result.line && !result.column);
        assert(!memcmp(result.code,(char[41]){0},41));
    }
    return result;
}

static void input_cases(void) {
    static char large[65537];
    memset(large,'x',sizeof(large));
    ddl(large,0,2,body,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl(large,1,2,body,2,PACKAGE_OK,PACKAGE_OK);
    ddl(large,65536,2,body,2,PACKAGE_OK,PACKAGE_OK);
    ddl(large,65537,2,body,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl(large,UINT32_MAX,2,body,2,PACKAGE_OK,PACKAGE_INPUT);
    large[65535]=0;
    ddl(large,65536,2,body,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl(NULL,1,2,body,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl("x",1,0,body,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl("x",1,3,body,2,PACKAGE_OK,PACKAGE_INPUT);

    const char utf8[]="/* \xd1\x91 \xe2\x82\xac \xf4\x8f\xbf\xbf */ create package p as end;";
    const uint8_t spec[]={1,0};
    ddl(utf8,sizeof(utf8)-1,1,spec,2,PACKAGE_OK,PACKAGE_OK);
    ddl(utf8,sizeof(utf8),1,spec,2,PACKAGE_OK,PACKAGE_INPUT);
    ddl("a\0b",3,1,spec,2,PACKAGE_OK,PACKAGE_INPUT);
    const char *bad[]={"\x80","\xff","\xc0\x80","\xc1\x81","\xc2","\xe2\x82",
                       "\xf0\x90\x80","\xe0\x9f\x80","\xed\xa0\x80","\xf0\x8f\x80\x80",
                       "\xf4\x90\x80\x80","\xf5\x80\x80\x80","\xe2X\x80","\xf1\x80\x80!"};
    for (size_t i=0;i<sizeof(bad)/sizeof(*bad);i++) {
        ddl(bad[i],(uint32_t)strlen(bad[i]),1,spec,2,PACKAGE_OK,PACKAGE_INPUT);
    }
}

static PackageResult compile_reply(const uint8_t *payload,uint32_t length,PackageStatus expected) {
    return ddl(compile,sizeof(compile)-1,PACKAGE_BODY,payload,length,PACKAGE_OK,expected);
}

static void result_cases(void) {
    PackageResult result=compile_reply(warning,sizeof(warning),PACKAGE_OK);
    assert(result.line==9 && result.column==14 && !strcmp(result.code,"UNKNOWN_NAME"));
    compile_reply(body,2,PACKAGE_OK);
    const uint8_t spec[]={1,1, 1,0,0,0, 1,0,0,0, 'A'};
    const char create[]="create package p as end;";
    result=ddl(create,sizeof(create)-1,PACKAGE_SPECIFICATION,spec,11,PACKAGE_OK,PACKAGE_OK);
    assert(result.line==1 && result.column==1 && !strcmp(result.code,"A"));

    for (uint32_t n=0;n<=10;n++) compile_reply(warning,n,PACKAGE_PROTOCOL);
    compile_reply((uint8_t[]){1,0},2,PACKAGE_PROTOCOL);
    compile_reply(spec,sizeof(spec),PACKAGE_PROTOCOL);
    compile_reply((uint8_t[]){2,2},2,PACKAGE_PROTOCOL);
    compile_reply((uint8_t[]){2,0,0},3,PACKAGE_PROTOCOL);
    // A command refusal keeps the channel usable. Incomplete exchanges do not.
    ddl(compile,sizeof(compile)-1,2,warning,0,PACKAGE_REJECTED,PACKAGE_REJECTED);
    ddl(compile,sizeof(compile)-1,2,warning,8,PACKAGE_TRANSPORT,PACKAGE_TRANSPORT);
    ddl(compile,sizeof(compile)-1,2,warning,0,PACKAGE_PROTOCOL,PACKAGE_PROTOCOL);
}

static void diagnostic_cases(void) {
    // The stored CREATE may be much longer than the ALTER sent here.
    uint8_t reply[51]={2,1, 1,0,1,0, 1,0,0,0, 'A','0','-','_'};
    PackageResult result=compile_reply(reply,14,PACKAGE_OK);
    assert(result.line==65537 && result.column==1 && !strcmp(result.code,"A0-_"));
    reply[6]=2;
    compile_reply(reply,14,PACKAGE_PROTOCOL);
    reply[4]=0;
    reply[6]=1;
    reply[8]=1;
    result=compile_reply(reply,14,PACKAGE_OK);
    assert(result.line==1 && result.column==65537);
    reply[8]=0;
    for (unsigned offset=2;offset<=6;offset+=4) {
        reply[offset]=0;
        compile_reply(reply,14,PACKAGE_PROTOCOL);
        reply[offset]=1;
    }
    memset(reply+2,0xff,4);
    reply[6]=3; // Would wrap the sum of zero-based offsets to zero in u32.
    compile_reply(reply,14,PACKAGE_PROTOCOL);
    memcpy(reply+2,warning+2,8);

    memset(reply+10,'Z',41);
    result=compile_reply(reply,50,PACKAGE_OK);
    assert(!memcmp(result.code,reply+10,40) && !result.code[40]);
    compile_reply(reply,51,PACKAGE_PROTOCOL);
    compile_reply(reply,UINT32_MAX,PACKAGE_PROTOCOL);
    const uint8_t bad[]={'0','-','_','a',' ','.',0,0xff};
    for (size_t i=0;i<sizeof(bad);i++) {
        reply[10]=bad[i];
        compile_reply(reply,11,PACKAGE_PROTOCOL);
        reply[10]='A';
        reply[11]=bad[i];
        compile_reply(reply,12,i<3 ? PACKAGE_OK : PACKAGE_PROTOCOL);
    }
}

int main(void) {
    hello_cases();
    input_cases();
    result_cases();
    diagnostic_cases();
    puts("PASS package G v12");
    return 0;
}
