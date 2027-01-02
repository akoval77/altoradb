#include "block-wire.h"
#include <string.h>

enum {
    HEADER_SIZE=8+1+4+4, SLOT_SIZE=1+4,
    MAX_REPLY=HEADER_SIZE+BLOCK_MAX_SLOTS*(1+BLOCK_MAX_NAME+SLOT_SIZE)
};

static uint64_t read_le(const uint8_t *p,unsigned size) {
    uint64_t value=0;
    for (unsigned i=0;i<size;i++) value|=(uint64_t)p[i]<<(8*i);
    return value;
}

static int valid_name(const uint8_t *name,uint8_t length) {
    for (unsigned i=0;i<length;i++) {
        uint8_t c=name[i];
        if (c>='A' && c<='Z') continue;
        if (i && (c=='_' || (c>='0' && c<='9'))) continue;
        return 0;
    }
    return 1;
}

static int prepared(BlockPlan *plan,const uint8_t *reply,uint32_t length) {
    if (length<HEADER_SIZE || length>MAX_REPLY) return 0;
    uint64_t id=read_le(reply,8);
    if (!id || reply[8]!=5 || read_le(reply+9,4)!=0) return 0;
    uint32_t count=(uint32_t)read_le(reply+13,4);
    if (count>BLOCK_MAX_SLOTS) return 0;

    // Names are grouped before the fixed-size direction/width pairs.
    BlockSlot *slots=plan->description.slots;
    uint32_t offset=HEADER_SIZE;
    for (uint32_t i=0;i<count;i++) {
        if (offset==length) return 0;
        uint8_t n=reply[offset++];
        if (!n || n>BLOCK_MAX_NAME || n>length-offset || !valid_name(reply+offset,n)) return 0;
        memcpy(slots[i].name,reply+offset,n);
        slots[i].name[n]=0;
        for (uint32_t j=0;j<i;j++) {
            if (!strcmp(slots[j].name,slots[i].name)) return 0;
        }
        offset+=n;
    }
    if (length-offset!=SLOT_SIZE*count) return 0;
    for (uint32_t i=0;i<count;i++) {
        uint8_t direction=reply[offset];
        uint32_t width=(uint32_t)read_le(reply+offset+1,4);
        if (direction<BLOCK_IN || direction>BLOCK_IN_OUT || (width && width!=BLOCK_MAX_TEXT))
            return 0;
        slots[i].direction=direction;
        slots[i].width=width;
        offset+=SLOT_SIZE;
    }
    plan->description.count=count;
    plan->id=id;
    return 1;
}

static PackageStatus finish(BlockPlan *plan,const PackageWire *wire,PackageStatus status) {
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) {
        wire->close(wire->context);
        *plan=(BlockPlan){0};
    }
    return status;
}

PackageStatus block_prepare(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const char *sql,uint32_t size) {
    if (!plan || plan->id || !wire || !wire->exchange || !wire->close || !session ||
        !package_sql_valid(sql,size)) return PACKAGE_INPUT;

    uint8_t reply[MAX_REPLY]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'P',(const uint8_t *)sql,size,
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (!prepared(plan,reply,length)) return finish(plan,wire,PACKAGE_PROTOCOL);
        plan->owner=*wire;
        plan->session=session;
    }
    return finish(plan,wire,status);
}

const BlockDescription *block_describe(const BlockPlan *plan) {
    return plan && plan->id ? &plan->description : NULL;
}

PackageStatus block_release(BlockPlan *plan,const PackageWire *wire,uint64_t session) {
    if (!plan || !plan->id || !wire || session!=plan->session ||
        wire->context!=plan->owner.context || wire->exchange!=plan->owner.exchange ||
        wire->close!=plan->owner.close) return PACKAGE_INPUT;

    uint8_t request[8],reply;
    for (unsigned i=0;i<8;i++) request[i]=(uint8_t)(plan->id>>(8*i));
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'R',request,sizeof(request),&reply,0,&length);
    if (status==PACKAGE_OK) {
        if (length) return finish(plan,wire,PACKAGE_PROTOCOL);
        *plan=(BlockPlan){0};
    }
    return finish(plan,wire,status);
}
