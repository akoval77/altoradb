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
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    assert(!peer->calls && !peer->closes);
    peer->calls++;
    assert(op=='H' && size==1 && request[0]==12);
    assert(capacity==31);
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
    Peer peer={payload,length,status,0,0};
    PackageWire wire={&peer,exchange,close_channel};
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
    Peer peer={valid,31,PACKAGE_OK,0,0};
    PackageWire wire={&peer,exchange,close_channel};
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

int main(void) {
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
    return 0;
}
