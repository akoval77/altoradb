#include "block-wire.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static const char sql[]="begin altora.stock_search.first_available(:p1,:p2,:p3); end;";
static const uint8_t stock[]={
    1,2,3,4,5,6,7,0x88, 5, 0,0,0,0, 3,0,0,0,
    2,'P','1', 2,'P','2', 2,'P','3',
    1,0,0,0,0, 2,0,0,0,0, 2,0xff,0x7f,0,0
};
_Static_assert(sizeof(stock)==41,"P payload");

typedef struct {
    const char *text;
    uint32_t size;
    const uint8_t *payload;
    uint32_t length;
    PackageStatus status;
    BlockSession blocks;
    unsigned prepares,releases,closes;
} Peer;

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    Peer *peer=context;
    assert(!peer->closes);
    if (op=='P') {
        ++peer->prepares;
        assert(size==peer->size && !memcmp(request,peer->text,size));
        if (peer->status==PACKAGE_REJECTED) peer->blocks.error="INVALID_PACKAGE";
    } else {
        assert(op=='R' && size==8 && !memcmp(request,stock,8));
        ++peer->releases;
    }
    if (peer->status!=PACKAGE_OK) return peer->status;
    // Also simulate a transport reporting an impossible length.
    if (peer->length<=capacity && peer->length) memcpy(reply,peer->payload,peer->length);
    *length=peer->length;
    return PACKAGE_OK;
}

static void close_channel(void *context) {
    Peer *peer=context;
    assert(!peer->closes);
    ++peer->closes;
    block_disconnect(&peer->blocks);
}

static PackageWire channel(Peer *peer) {
    static const uint64_t session=11;
    peer->blocks=(BlockSession){peer,&session,"",NULL,NULL};
    return (PackageWire){peer,exchange,close_channel,&peer->blocks};
}

static void lifecycle(PackageStatus release_status,uint32_t release_length,PackageStatus expected) {
    Peer peer={.text=sql,.size=sizeof(sql)-1,.payload=stock,.length=sizeof(stock)};
    PackageWire wire=channel(&peer);
    BlockPlan plan={0};
    assert(!block_describe(&plan));
    peer.status=PACKAGE_REJECTED;
    assert(block_prepare(&plan,&wire,11,sql,sizeof(sql)-1)==PACKAGE_REJECTED);
    assert(!strcmp(peer.blocks.error,"INVALID_PACKAGE") && !block_describe(&plan));
    assert(block_release(&plan,&wire,11)==PACKAGE_INPUT);
    assert(peer.prepares==1 && !peer.releases && !peer.closes);

    peer.status=PACKAGE_OK;
    assert(block_prepare(&plan,&wire,11,sql,sizeof(sql)-1)==PACKAGE_OK);
    assert(plan.id==UINT64_C(0x8807060504030201));
    assert(block_prepare(&plan,&wire,11,sql,sizeof(sql)-1)==PACKAGE_INPUT);
    for (unsigned n=0;n<2;n++) {
        const BlockDescription *d=block_describe(&plan);
        assert(d && d->count==3);
        const BlockSlot *s=d->slots;
        assert(!strcmp(s[0].name,"P1") && s[0].direction==1 && !s[0].width);
        assert(!strcmp(s[1].name,"P2") && s[1].direction==2 && !s[1].width);
        assert(!strcmp(s[2].name,"P3") && s[2].direction==2 && s[2].width==32767);
    }
    PackageWire other={NULL,exchange,close_channel,&peer.blocks};
    assert(block_release(&plan,&other,11)==PACKAGE_INPUT);
    assert(block_release(&plan,&wire,22)==PACKAGE_INPUT);
    assert(peer.prepares==2 && !peer.releases && !peer.closes);
    peer.status=release_status;
    peer.length=release_length;
    assert(block_release(&plan,&wire,11)==expected);
    assert(!block_describe(&plan) && block_release(&plan,&wire,11)==PACKAGE_INPUT);
    assert(peer.prepares==2 && peer.releases==1 && peer.closes==(expected!=PACKAGE_OK));
}

static void invalid(const uint8_t *payload,uint32_t length,PackageStatus status) {
    Peer peer={.text=sql,.size=sizeof(sql)-1,.payload=payload,.length=length,.status=status};
    PackageWire wire=channel(&peer);
    BlockPlan plan={0};
    PackageStatus expected=status==PACKAGE_OK ? PACKAGE_PROTOCOL : status;
    assert(block_prepare(&plan,&wire,11,sql,sizeof(sql)-1)==expected);
    assert(!block_describe(&plan) && block_release(&plan,&wire,11)==PACKAGE_INPUT);
    assert(peer.prepares==1 && !peer.releases && peer.closes==1);
}

static void bad_replies(void) {
    for (unsigned n=0;n<sizeof(stock);n++) invalid(stock,n,PACKAGE_OK);
    invalid(stock,UINT32_MAX,PACKAGE_OK);
    invalid(stock,0,PACKAGE_PROTOCOL);
    invalid(stock,0,PACKAGE_TRANSPORT);
    uint8_t bytes[sizeof(stock)+1]={0};
    memcpy(bytes,stock,sizeof(stock));
    invalid(bytes,sizeof(bytes),PACKAGE_OK);
    memset(bytes,0,8);
    invalid(bytes,sizeof(stock),PACKAGE_OK);
    const uint8_t changes[][2]={
        {8,4},{9,1},{12,1},{13,33},{16,1}, // kind, columns, count
        {17,0},{17,31},{18,'0'},{18,'_'},{18,'p'},{19,'-'},{19,0},{19,0xff},
        {25,'1'}, // duplicate of the first name
        {26,0},{31,4},{36,255},{27,8},{32,16},{37,0},{38,0x80},{40,1}
    };
    for (unsigned i=0;i<sizeof(changes)/sizeof(*changes);i++) {
        memcpy(bytes,stock,sizeof(stock));
        bytes[changes[i][0]]=changes[i][1];
        invalid(bytes,sizeof(stock),PACKAGE_OK);
    }
}

static void boundaries(void) {
    static char large[65537];
    memset(large,'x',sizeof(large));
    uint8_t bytes[17+32*(31+5)]={0};
    memcpy(bytes,stock,13);
    Peer peer={.text=large,.size=1,.payload=bytes,.length=17};
    PackageWire wire=channel(&peer);
    BlockPlan plan={0};
    assert(block_prepare(&plan,&wire,11,NULL,1)==PACKAGE_INPUT);
    assert(block_prepare(&plan,&wire,11,large,0)==PACKAGE_INPUT);
    assert(block_prepare(&plan,&wire,11,large,65537)==PACKAGE_INPUT);
    assert(block_prepare(&plan,&wire,11,"x\0y",3)==PACKAGE_INPUT);
    assert(block_prepare(&plan,&wire,11,"\xed\xa0\x80",3)==PACKAGE_INPUT);
    assert(block_prepare(&plan,&wire,0,large,1)==PACKAGE_INPUT);
    assert(!peer.prepares && !peer.closes);

    assert(block_prepare(&plan,&wire,11,large,1)==PACKAGE_OK);
    assert(block_describe(&plan) && !block_describe(&plan)->count);
    peer.length=0;
    assert(block_release(&plan,&wire,11)==PACKAGE_OK);

    bytes[13]=32;
    for (unsigned i=0;i<32;i++) {
        uint8_t *name=bytes+17+i*31;
        name[0]=30;
        name[1]='A';
        memset(name+2,'_',27);
        name[29]=(uint8_t)('0'+i/10);
        name[30]=(uint8_t)('0'+i%10);
        bytes[17+32*31+i*5]=3;
    }
    peer.length=sizeof(bytes);
    peer.size=65536;
    memcpy(large+65534,"\xd1\x91",2);
    assert(block_prepare(&plan,&wire,11,large,65536)==PACKAGE_OK);
    const BlockDescription *d=block_describe(&plan);
    assert(d && d->count==32 && d->slots[31].direction==3);
    assert(strlen(d->slots[31].name)==30 && !strcmp(d->slots[31].name+28,"31"));
    peer.length=0;
    assert(block_release(&plan,&wire,11)==PACKAGE_OK);
    assert(peer.prepares==2 && peer.releases==2 && !peer.closes);
}

int main(void) {
    lifecycle(PACKAGE_OK,0,PACKAGE_OK);
    lifecycle(PACKAGE_OK,1,PACKAGE_PROTOCOL);
    lifecycle(PACKAGE_TRANSPORT,0,PACKAGE_TRANSPORT);
    bad_replies();
    boundaries();
    puts("PASS block P/R v12");
    return 0;
}
