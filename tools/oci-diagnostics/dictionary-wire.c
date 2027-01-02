#include "dictionary-wire.h"
#include <string.h>

enum {
    PREFIX=8+1+4, DESCRIPTOR=8,
    MAX_PREPARED=PREFIX+4+DICTIONARY_MAX_COLUMNS*(1+DICTIONARY_MAX_NAME+DESCRIPTOR)
};

static uint64_t read_le(const uint8_t *p,unsigned size) {
    uint64_t value=0;
    for (unsigned i=0;i<size;i++) value|=(uint64_t)p[i]<<(8*i);
    return value;
}

static void write_id(uint8_t *p,uint64_t id) {
    for (unsigned i=0;i<8;i++) p[i]=(uint8_t)(id>>(8*i));
}

static int valid_projection(const DictionaryDescription *projection) {
    if (!projection || !projection->count || projection->count>DICTIONARY_MAX_COLUMNS) return 0;
    for (uint32_t i=0;i<projection->count;i++) {
        const DictionaryColumn *c=&projection->columns[i];
        if (!c->name[0] || !memchr(c->name,0,sizeof(c->name))) return 0;
        int length=!strcmp(c->name,"DATA_LENGTH");
        if (c->nulls!=(length ? DICTIONARY_NULLABLE : DICTIONARY_REQUIRED) || c->scale)
            return 0;
        if (c->tag==DICTIONARY_NUMBER) {
            if (c->precision!=19 || c->width!=8) return 0;
        } else if (c->tag!=DICTIONARY_TEXT || length || c->precision ||
                   !c->width || c->width>4000) return 0;
    }
    return 1;
}

static int prepared(const uint8_t *reply,uint32_t length,const DictionaryDescription *expected) {
    if (length<PREFIX || length>MAX_PREPARED || !read_le(reply,8) || reply[8]!=1 ||
        read_le(reply+9,4)!=expected->count) return 0;

    // P groups the column names first, then the (empty) parameter list,
    // then the descriptors. Projection order matters, even for duplicate names.
    uint32_t offset=PREFIX;
    for (uint32_t i=0;i<expected->count;i++) {
        if (offset==length) return 0;
        uint8_t n=reply[offset++];
        const char *name=expected->columns[i].name;
        if (n!=strlen(name) || n>length-offset || memcmp(reply+offset,name,n)) return 0;
        offset+=n;
    }
    if (length-offset!=4+expected->count*DESCRIPTOR || read_le(reply+offset,4)) return 0;
    offset+=4;
    for (uint32_t i=0;i<expected->count;i++,offset+=DESCRIPTOR) {
        const DictionaryColumn *c=&expected->columns[i];
        const uint8_t *p=reply+offset;
        if (p[0]!=c->tag || p[1]!=c->nulls || p[2]!=c->precision || p[3]!=c->scale ||
            read_le(p+4,4)!=c->width) return 0;
    }
    return 1;
}

static PackageStatus finish(DictionaryPlan *plan,const PackageWire *wire,PackageStatus status) {
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) {
        wire->close(wire->context);
        *plan=(DictionaryPlan){0};
    }
    return status;
}

PackageStatus dictionary_prepare(DictionaryPlan *plan,const PackageWire *wire,
                                 const char *sql,uint32_t size,
                                 const DictionaryDescription *projection) {
    if (!plan || plan->id || !wire || !wire->exchange || !wire->close ||
        !package_sql_valid(sql,size) || !valid_projection(projection)) return PACKAGE_INPUT;

    uint8_t reply[MAX_PREPARED]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'P',(const uint8_t *)sql,size,
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (!prepared(reply,length,projection)) return finish(plan,wire,PACKAGE_PROTOCOL);
        plan->owner=*wire;
        plan->id=read_le(reply,8);
        plan->description=*projection;
    }
    return finish(plan,wire,status);
}

const DictionaryDescription *dictionary_describe(const DictionaryPlan *plan) {
    return plan && plan->id ? &plan->description : NULL;
}

PackageStatus dictionary_execute(DictionaryPlan *plan) {
    if (!plan || !plan->id) return PACKAGE_INPUT;
    const PackageWire *wire=&plan->owner;
    uint8_t request[8+4]={0},reply[1+8]={0};
    write_id(request,plan->id);
    uint32_t length=0;
    // The server drops the old cursor before evaluating the next SELECT.
    plan->cursor=0;
    PackageStatus status=wire->exchange(wire->context,'E',request,sizeof(request),
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (length!=sizeof(reply) || reply[0]!=1 || !read_le(reply+1,8))
            return finish(plan,wire,PACKAGE_PROTOCOL);
        plan->cursor=read_le(reply+1,8);
    }
    return finish(plan,wire,status);
}

static PackageStatus close_id(DictionaryPlan *plan,uint8_t op,uint64_t id) {
    const PackageWire *wire=&plan->owner;
    uint8_t request[8],reply;
    write_id(request,id);
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,op,request,sizeof(request),&reply,0,&length);
    if (status==PACKAGE_OK && length) status=PACKAGE_PROTOCOL;
    return finish(plan,wire,status);
}

PackageStatus dictionary_close_cursor(DictionaryPlan *plan) {
    if (!plan || !plan->cursor) return PACKAGE_INPUT;
    PackageStatus status=close_id(plan,'X',plan->cursor);
    if (status==PACKAGE_OK) plan->cursor=0;
    return status;
}

PackageStatus dictionary_release(DictionaryPlan *plan) {
    if (!plan || !plan->id) return PACKAGE_INPUT;
    PackageStatus status=close_id(plan,'R',plan->id);
    if (status==PACKAGE_OK) *plan=(DictionaryPlan){0};
    return status;
}
