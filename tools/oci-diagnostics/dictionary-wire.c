#include "package-plans.h"
#include <stdlib.h>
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

static int dictionary_matches(const DictionaryDescription *a,const DictionaryDescription *b) {
    if (a->count!=b->count) return 0;
    for (uint32_t i=0;i<a->count;i++) {
        const DictionaryColumn *x=&a->columns[i],*y=&b->columns[i];
        if (strcmp(x->name,y->name) || x->tag!=y->tag || x->nulls!=y->nulls ||
            x->precision!=y->precision || x->scale!=y->scale || x->width!=y->width) return 0;
    }
    return 1;
}

// A valid v12 decimal or date can only be a change of projection here.
// Never use a malformed descriptor, even for a plan we intend to release.
static int valid_descriptor(const DictionaryColumn *c) {
    if (c->nulls>DICTIONARY_NULLABLE) return 0;
    switch (c->tag) {
    case DICTIONARY_NUMBER: return c->precision==19 && !c->scale && c->width==8;
    case DICTIONARY_TEXT: return !c->precision && !c->scale && c->width && c->width<=4000;
    case 3: return c->precision && c->precision<=38 && c->scale<=c->precision && c->width==16;
    case 4: return !c->precision && !c->scale && c->width==7;
    default: return 0;
    }
}

// Decode independently of the expected projection. A changed description
// still represents a real server plan, which the deferred path must release.
int dictionary_accept(DictionaryPlan *plan,const PackageWire *wire,const uint8_t *reply,
                      uint32_t length,const DictionaryDescription *expected,int *matches) {
    if (length<PREFIX || length>MAX_PREPARED || !read_le(reply,8) || reply[8]!=1 ||
        !package_plan_available(wire->blocks,read_le(reply,8))) return 0;
    uint32_t count=(uint32_t)read_le(reply+9,4);
    if (!count || count>DICTIONARY_MAX_COLUMNS) return 0;
    DictionaryDescription d={.count=count};
    uint32_t offset=PREFIX;
    for (uint32_t i=0;i<count;i++) {
        if (offset==length) return 0;
        uint8_t n=reply[offset++];
        if (!n || n>DICTIONARY_MAX_NAME || n>length-offset || memchr(reply+offset,0,n)) return 0;
        memcpy(d.columns[i].name,reply+offset,n);
        offset+=n;
    }
    if (length-offset!=4+count*DESCRIPTOR || read_le(reply+offset,4)) return 0;
    offset+=4;
    for (uint32_t i=0;i<count;i++,offset+=DESCRIPTOR) {
        DictionaryColumn *c=&d.columns[i];
        const uint8_t *p=reply+offset;
        c->tag=p[0];
        c->nulls=p[1];
        c->precision=p[2];
        c->scale=p[3];
        c->width=(uint32_t)read_le(p+4,4);
        if (!valid_descriptor(c)) return 0;
    }
    // Only a matching projection may be executed. Other complete replies
    // are registered for R only, without deriving buffer sizes from them.
    *matches=expected && dictionary_matches(&d,expected);
    plan->owner=*wire;
    plan->session=*wire->blocks->session;
    plan->id=read_le(reply,8);
    plan->description=d;
    plan->next=wire->blocks->dictionary;
    wire->blocks->dictionary=plan;
    if (*matches) {
        for (uint32_t i=0;i<count;i++) {
            const DictionaryColumn *c=&d.columns[i];
            plan->row_width+=c->tag==DICTIONARY_NUMBER ? 9 : 5+c->width;
        }
    }
    return 1;
}

static void drop_batch(DictionaryPlan *plan) {
    free((void *)plan->batch.cells);
    plan->batch=(DictionaryBatch){0};
}

static void drop_cursor(DictionaryPlan *plan) {
    drop_batch(plan);
    plan->cursor=0;
    plan->received=0;
    plan->exhausted=0;
}

static void forget(DictionaryPlan *plan) {
    DictionaryPlan **link=&plan->owner.blocks->dictionary;
    while (*link && *link!=plan) link=&(*link)->next;
    if (*link) *link=plan->next;
    drop_batch(plan);
    *plan=(DictionaryPlan){0};
}

void dictionary_disconnect(BlockSession *session) {
    while (session->dictionary) forget(session->dictionary);
}

static int live(const DictionaryPlan *plan) {
    if (!plan || !plan->id) return 0;
    const BlockSession *s=plan->owner.blocks;
    if (!s || s->context!=plan->owner.context || !s->session || *s->session!=plan->session)
        return 0;
    for (const DictionaryPlan *p=s->dictionary;p;p=p->next) {
        if (p==plan) return 1;
    }
    return 0;
}

static PackageStatus finish(DictionaryPlan *plan,const PackageWire *wire,PackageStatus status) {
    if (status==PACKAGE_REJECTED && plan->id) {
        const char *code=wire->blocks->error;
        if (!strcmp(code,"NO_STATEMENT")) forget(plan);
        else if (!strcmp(code,"NO_CURSOR")) drop_cursor(plan);
    }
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
        !wire->blocks || wire->blocks->context!=wire->context || !wire->blocks->error ||
        !wire->blocks->session || !*wire->blocks->session ||
        !package_sql_valid(sql,size) || !valid_projection(projection)) return PACKAGE_INPUT;

    uint8_t reply[MAX_PREPARED]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'P',(const uint8_t *)sql,size,
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        int matches;
        if (!dictionary_accept(plan,wire,reply,length,projection,&matches) || !matches)
            return finish(plan,wire,PACKAGE_PROTOCOL);
    }
    return finish(plan,wire,status);
}

const DictionaryDescription *dictionary_describe(const DictionaryPlan *plan) {
    return live(plan) ? &plan->description : NULL;
}

PackageStatus dictionary_execute(DictionaryPlan *plan) {
    if (!live(plan)) return PACKAGE_INPUT;
    const PackageWire *wire=&plan->owner;
    uint8_t request[8+4]={0},reply[1+8]={0};
    write_id(request,plan->id);
    uint32_t length=0;
    // The server drops the old cursor before evaluating the next SELECT.
    drop_cursor(plan);
    PackageStatus status=wire->exchange(wire->context,'E',request,sizeof(request),
                                        reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (length!=sizeof(reply) || reply[0]!=1 || !read_le(reply+1,8))
            return finish(plan,wire,PACKAGE_PROTOCOL);
        uint64_t cursor=read_le(reply+1,8);
        for (DictionaryPlan *p=wire->blocks->dictionary;p;p=p->next) {
            if (p->cursor==cursor) return finish(plan,wire,PACKAGE_PROTOCOL);
        }
        plan->cursor=cursor;
    }
    return finish(plan,wire,status);
}

static PackageStatus close_id(DictionaryPlan *plan,uint8_t op,uint64_t id) {
    const PackageWire *wire=&plan->owner;
    uint8_t request[8],reply;
    write_id(request,id);
    uint32_t length=0;
    drop_batch(plan);
    PackageStatus status=wire->exchange(wire->context,op,request,sizeof(request),&reply,0,&length);
    if (status==PACKAGE_OK && length) status=PACKAGE_PROTOCOL;
    return finish(plan,wire,status);
}

PackageStatus dictionary_close_cursor(DictionaryPlan *plan) {
    if (!live(plan) || !plan->cursor) return PACKAGE_INPUT;
    PackageStatus status=close_id(plan,'X',plan->cursor);
    if (status==PACKAGE_OK) drop_cursor(plan);
    return status;
}

PackageStatus dictionary_release(DictionaryPlan *plan) {
    if (!live(plan)) return PACKAGE_INPUT;
    PackageStatus status=close_id(plan,'R',plan->id);
    if (status==PACKAGE_OK) forget(plan);
    return status;
}

uint32_t dictionary_limit(const DictionaryPlan *plan) {
    if (!live(plan) || !plan->row_width) return 0;
    // The frame includes status, request ID and row count.
    uint32_t rows=((1u<<20)-13)/plan->row_width;
    return rows<1024 ? rows : 1024;
}

static int decode(const DictionaryDescription *d,DictionaryCell *cells,
                  const uint8_t *reply,uint32_t length,uint32_t rows) {
    uint32_t offset=4;
    for (uint32_t row=0;row<rows;row++) {
        for (uint32_t i=0;i<d->count;i++) {
            const DictionaryColumn *column=&d->columns[i];
            if (offset==length) return 0;
            DictionaryCell *cell=cells++;
            *cell=(DictionaryCell){.tag=reply[offset++]};
            if (cell->tag==DICTIONARY_NULL) {
                if (column->nulls!=DICTIONARY_NULLABLE) return 0;
                continue;
            }
            if (cell->tag!=column->tag) return 0;
            if (cell->tag==DICTIONARY_NUMBER) {
                if (length-offset<8) return 0;
                uint64_t raw=read_le(reply+offset,8);
                cell->number=raw<=INT64_MAX ? (int64_t)raw : -1-(int64_t)~raw;
                offset+=8;
            } else {
                if (length-offset<4) return 0;
                uint32_t n=(uint32_t)read_le(reply+offset,4);
                offset+=4;
                cell->text=(const char *)reply+offset;
                if (n>length-offset || n>column->width ||
                    (n && !package_sql_valid(cell->text,n))) return 0;
                cell->length=n;
                offset+=n;
            }
        }
    }
    return offset==length;
}

// E enforces the server's 2 MiB allocation budget. Encoded cells give a
// lower bound on its cost. Even exhausted cursors are charged until X/R/E.
static int fits_session(const BlockSession *session,uint32_t bytes) {
    for (const DictionaryPlan *p=session->dictionary;p;p=p->next) bytes+=p->received;
    return bytes<=(2u<<20);
}

PackageStatus dictionary_fetch(DictionaryPlan *plan,uint32_t limit) {
    if (!live(plan)) return PACKAGE_INPUT;
    drop_batch(plan);
    if (!plan->cursor || plan->exhausted || !limit || limit>dictionary_limit(plan))
        return PACKAGE_INPUT;

    // At most 1024*32 cells and a single frame. Keep the text bytes in
    // the same allocation as the cells, private until the last byte checks.
    const DictionaryDescription *d=&plan->description;
    uint32_t capacity=4+limit*plan->row_width;
    size_t slots=limit*d->count;
    DictionaryCell *cells=malloc(slots*sizeof(*cells)+capacity);
    if (!cells) return PACKAGE_INPUT;
    uint8_t *reply=(uint8_t *)(cells+slots);
    uint8_t request[8+4];
    write_id(request,plan->cursor);
    for (unsigned i=0;i<4;i++) request[8+i]=(uint8_t)(limit>>(8*i));
    const PackageWire *wire=&plan->owner;
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'F',request,sizeof(request),
                                        reply,capacity,&length);
    if (status==PACKAGE_OK) {
        if (length>=4 && length<=capacity && fits_session(wire->blocks,length-4)) {
            uint32_t rows=(uint32_t)read_le(reply,4);
            if (rows<=limit && decode(d,cells,reply,length,rows)) {
                plan->batch=(DictionaryBatch){rows,cells};
                plan->received+=length-4;
                plan->exhausted=rows<limit;
                return PACKAGE_OK;
            }
        }
        status=PACKAGE_PROTOCOL;
    }
    free(cells);
    return finish(plan,wire,status);
}

const DictionaryBatch *dictionary_batch(const DictionaryPlan *plan) {
    return live(plan) && plan->batch.cells ? &plan->batch : NULL;
}
