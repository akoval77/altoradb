#include "package-plans.h"
#include <stdlib.h>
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

void block_disconnect(BlockSession *blocks) {
    while (blocks->plans) {
        BlockPlan *plan=blocks->plans;
        blocks->plans=plan->next;
        *plan=(BlockPlan){0};
    }
}

static void forget(BlockPlan *plan) {
    BlockPlan **link=&plan->owner.blocks->plans;
    while (*link && *link!=plan) link=&(*link)->next;
    if (*link) *link=plan->next;
    *plan=(BlockPlan){0};
}

static PackageStatus finish(BlockPlan *plan,const PackageWire *wire,PackageStatus status) {
    if (status==PACKAGE_REJECTED && plan->id) {
        const char *code=wire->blocks->error;
        if (!strcmp(code,"NO_STATEMENT")) forget(plan);
        else if (!strcmp(code,"STALE_PACKAGE")) {
            plan->available=0;
            plan->stale=1;
        }
    }
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) {
        wire->close(wire->context);
        *plan=(BlockPlan){0}; // P may have failed before registration.
    }
    return status;
}

PackageStatus block_prepare(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const char *sql,uint32_t size) {
    if (!plan || plan->id || !wire || !wire->exchange || !wire->close || !session ||
        !wire->blocks || wire->context!=wire->blocks->context ||
        !wire->blocks->session || session!=*wire->blocks->session ||
        !wire->blocks->error || !package_sql_valid(sql,size)) return PACKAGE_INPUT;

    uint8_t reply[MAX_REPLY]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'P',(const uint8_t *)sql,size,
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK && !block_accept(plan,wire,reply,length)) status=PACKAGE_PROTOCOL;
    return finish(plan,wire,status);
}

int block_accept(BlockPlan *plan,const PackageWire *wire,const uint8_t *reply,uint32_t length) {
    if (!prepared(plan,reply,length) || !package_plan_available(wire->blocks,plan->id)) return 0;
    plan->owner=*wire;
    plan->session=*wire->blocks->session;
    plan->next=wire->blocks->plans;
    wire->blocks->plans=plan;
    return 1;
}

static int registered(const BlockPlan *plan) {
    if (!plan || !plan->id || !plan->owner.blocks) return 0;
    for (BlockPlan *p=plan->owner.blocks->plans;p;p=p->next) {
        if (p==plan) return 1;
    }
    return 0;
}

const BlockDescription *block_describe(const BlockPlan *plan) {
    return registered(plan) && !plan->stale ? &plan->description : NULL;
}

static int owns(const BlockPlan *plan,const PackageWire *wire,uint64_t session) {
    return registered(plan) && wire && session==plan->session &&
           wire->context==plan->owner.context && wire->exchange==plan->owner.exchange &&
           wire->close==plan->owner.close && wire->blocks==plan->owner.blocks &&
           session==*wire->blocks->session;
}

static uint8_t *write_le(uint8_t *p,uint64_t value,unsigned size) {
    for (unsigned i=0;i<size;i++) *p++=(uint8_t)(value>>(8*i));
    return p;
}

PackageStatus block_release(BlockPlan *plan,const PackageWire *wire,uint64_t session) {
    if (!owns(plan,wire,session)) return PACKAGE_INPUT;

    uint8_t request[8],reply;
    write_le(request,plan->id,8);
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'R',request,sizeof(request),&reply,0,&length);
    if (status==PACKAGE_OK) {
        if (length) return finish(plan,wire,PACKAGE_PROTOCOL);
        forget(plan);
    }
    return finish(plan,wire,status);
}

// A frame includes the opcode/status and request ID, but not the length prefix.
enum { PAYLOAD_LIMIT=(1<<20)-1-8 };

typedef struct {
    uint32_t request,reply,outputs;
} CallSize;

static uint32_t number_bytes(int64_t n) {
    return n<INT32_MIN || n>INT32_MAX ? 8 : 4;
}

static uint8_t input_tag(const BlockValue *v) {
    return v->tag==BLOCK_TEXT && !v->length ? BLOCK_NULL : v->tag;
}

static int measure(const BlockDescription *d,const BlockBind *binds,CallSize *size) {
    // At most 32 slots, each charged at most 32767 bytes plus fixed fields.
    *size=(CallSize){.request=8+4,.reply=1+4};
    for (uint32_t i=0;i<d->count;i++) {
        const BlockSlot *slot=&d->slots[i];
        const BlockBind *b=&binds[i];
        const BlockValue *v=&b->input;
        ++size->request;
        if (slot->direction!=BLOCK_OUT) {
            ++size->request;
            if (v->tag==BLOCK_NUMBER && !slot->width) {
                size->request+=8;
            } else if (v->tag==BLOCK_TEXT && slot->width) {
                if (v->length>slot->width || (v->length && !package_sql_valid(v->text,v->length)))
                    return 0;
                if (v->length) size->request+=4+v->length;
            } else if (v->tag!=BLOCK_NULL) return 0;
        } else if (v->tag!=BLOCK_NULL) return 0;

        if (slot->direction==BLOCK_IN) {
            if (b->capacity || b->output) return 0;
            continue;
        }
        ++size->outputs;
        size->request+=4;
        if (slot->width) {
            if ((b->capacity && !b->output) ||
                (v->tag==BLOCK_TEXT && v->length>b->capacity)) return 0;
            size->reply+=1+4+(b->capacity<slot->width ? b->capacity : slot->width);
        } else {
            uint32_t minimum=v->tag==BLOCK_NUMBER ? number_bytes(v->number) : 4;
            if (b->output || b->capacity<minimum) return 0;
            size->reply+=1+8;
        }
    }
    return size->request<=PAYLOAD_LIMIT && size->reply<=PAYLOAD_LIMIT;
}

int block_inputs_fit(const BlockDescription *description,const BlockBind *binds) {
    CallSize size;
    return measure(description,binds,&size);
}

static void encode(uint8_t *p,const BlockPlan *plan,const BlockBind *binds) {
    p=write_le(p,plan->id,8);
    p=write_le(p,plan->description.count,4);
    for (uint32_t i=0;i<plan->description.count;i++) {
        uint8_t direction=plan->description.slots[i].direction;
        *p++=direction;
        if (direction!=BLOCK_OUT) {
            const BlockValue *v=&binds[i].input;
            uint8_t tag=input_tag(v);
            *p++=tag;
            if (tag==BLOCK_NUMBER) p=write_le(p,(uint64_t)v->number,8);
            if (tag==BLOCK_TEXT) {
                p=write_le(p,v->length,4);
                memcpy(p,v->text,v->length);
                p+=v->length;
            }
        }
        if (direction!=BLOCK_IN) p=write_le(p,binds[i].capacity,4);
    }
}

static int decode(BlockPlan *plan,const BlockBind *binds,const uint8_t *reply,
                  uint32_t length,uint32_t outputs) {
    if (length<5 || reply[0]!=3 || read_le(reply+1,4)!=outputs) return 0;
    BlockValue values[BLOCK_MAX_SLOTS]={0};
    uint32_t offset=5;
    for (uint32_t i=0;i<plan->description.count;i++) {
        const BlockSlot *slot=&plan->description.slots[i];
        if (slot->direction==BLOCK_IN) continue;
        if (offset==length) return 0;
        BlockValue *v=&values[i];
        v->tag=reply[offset++];
        if (v->tag==BLOCK_NULL) continue;
        if (!slot->width) {
            if (v->tag!=BLOCK_NUMBER || length-offset<8) return 0;
            uint64_t raw=read_le(reply+offset,8);
            // Avoid an implementation-defined conversion for negative i64.
            v->number=raw<=INT64_MAX ? (int64_t)raw : -1-(int64_t)~raw;
            if (number_bytes(v->number)>binds[i].capacity) return 0;
            offset+=8;
        } else {
            if (v->tag!=BLOCK_TEXT || length-offset<4) return 0;
            v->length=(uint32_t)read_le(reply+offset,4);
            offset+=4;
            v->text=(const char *)reply+offset;
            if (v->length>slot->width || v->length>binds[i].capacity || v->length>length-offset ||
                (v->length && !package_sql_valid(v->text,v->length))) return 0;
            offset+=v->length;
        }
    }
    if (offset!=length) return 0;

    // Do not touch any caller buffer until the entire reply is valid.
    for (uint32_t i=0;i<plan->description.count;i++) {
        BlockValue *v=&values[i];
        if (v->tag==BLOCK_TEXT) {
            if (v->length) memcpy(binds[i].output,v->text,v->length);
            v->text=binds[i].output;
        }
        plan->outputs[i]=*v;
    }
    plan->available=1;
    return 1;
}

PackageStatus block_execute(BlockPlan *plan,const PackageWire *wire,uint64_t session,
                            const BlockBind *binds,uint32_t count) {
    if (!plan) return PACKAGE_INPUT;
    plan->available=0;
    CallSize size;
    if (plan->stale || !owns(plan,wire,session) || count!=plan->description.count ||
        (count && !binds) ||
        !measure(&plan->description,binds,&size)) return PACKAGE_INPUT;

    uint8_t *request=malloc(size.request+size.reply);
    if (!request) return PACKAGE_INPUT;
    encode(request,plan,binds);
    uint8_t *reply=request+size.request;
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'E',request,size.request,
                                        reply,size.reply,&length);
    if (status==PACKAGE_OK && (length>size.reply || !decode(plan,binds,reply,length,size.outputs)))
        status=PACKAGE_PROTOCOL;
    free(request);
    return finish(plan,wire,status);
}

const BlockValue *block_output(const BlockPlan *plan,uint32_t slot) {
    if (!registered(plan) || !plan->available || slot>=plan->description.count ||
        plan->description.slots[slot].direction==BLOCK_IN) return NULL;
    return &plan->outputs[slot];
}
