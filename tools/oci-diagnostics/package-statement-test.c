#include "package-statement.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static const char sql[]="create or replace package body body.p as procedure f is "
                        "begin null; null; end; end; -- keep this comment";

typedef struct {
    unsigned calls,closes;
    PackageStatus status;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    assert(!peer->closes && op=='G');
    assert(size==sizeof(sql)-1 && !memcmp(request,sql,size));
    ++peer->calls;
    if (peer->status!=PACKAGE_OK) return peer->status;
    assert(capacity>=2);
    reply[0]=PACKAGE_BODY;
    reply[1]=0;
    *length=2;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    ++peer->closes;
}

int main(void) {
    Peer first={0},second={0};
    PackageWire wire={&first,exchange,close_channel,NULL};
    PackageResult result;
    assert(!package_prepare("commit",6));
    assert(!package_prepare(sql,sizeof(sql))); // trailing NUL
    const char bad[]="create package p as \xff";
    assert(!package_prepare(bad,sizeof(bad)-1));

    char source[sizeof(sql)];
    memcpy(source,sql,sizeof(sql));
    PackageStatement *s=package_prepare(source,sizeof(source)-1);
    memset(source,0,sizeof(source));
    assert(s && package_describe(s)==PACKAGE_BODY);
    assert(package_execute(s,&wire,0,&result)==PACKAGE_INPUT);
    assert(package_execute(s,&wire,11,NULL)==PACKAGE_INPUT);
    assert(!first.calls && !second.calls);

    wire.context=&second;
    assert(package_execute(s,&wire,22,&result)==PACKAGE_OK);
    assert(result.part==PACKAGE_BODY && !result.invalid);
    assert(package_describe(s)==PACKAGE_BODY);
    assert(!first.calls && second.calls==1);

    // Reusing the wrapper with another context or session cannot redirect G.
    wire.context=&first;
    assert(package_execute(s,&wire,22,&result)==PACKAGE_INPUT);
    assert(!result.part);
    wire.context=&second;
    assert(package_execute(s,&wire,33,&result)==PACKAGE_INPUT);
    assert(!first.calls && second.calls==1 && !first.closes && !second.closes);

    PackageWire same={&second,exchange,close_channel,NULL};
    second.status=PACKAGE_REJECTED;
    assert(package_execute(s,&same,22,&result)==PACKAGE_REJECTED);
    assert(second.calls==2 && !second.closes);
    second.status=PACKAGE_TRANSPORT;
    assert(package_execute(s,&same,22,&result)==PACKAGE_TRANSPORT);
    assert(package_execute(s,&same,22,&result)==PACKAGE_INPUT);
    assert(second.calls==3 && second.closes==1);
    package_release(s);

    // A new statement can independently select the first connection.
    s=package_prepare(sql,sizeof(sql)-1);
    wire.context=&first;
    assert(package_execute(s,&wire,11,&result)==PACKAGE_OK);
    assert(first.calls==1 && !first.closes && second.calls==3);
    package_release(s);
    puts("PASS package statement v12");
    return 0;
}
