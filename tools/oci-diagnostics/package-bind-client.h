#ifndef ALTORA_PACKAGE_BIND_CLIENT_H
#define ALTORA_PACKAGE_BIND_CLIENT_H

// Shared client state and fixed calls for the Linux Bind and Define probes.
#include "block-bind.h"
#include "package-loopback.h"
#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum { SEARCH, GET, PUT, ENABLE, PLANS };
static const struct {
    const char *sql;
    uint32_t count;
    BlockSlot slots[3];
} statements[PLANS]={
    [SEARCH]={"begin altora.stock_search.first_available(:p1,:p2,:p3); end;",3,
              {{"P1",BLOCK_IN,0},{"P2",BLOCK_OUT,0},{"P3",BLOCK_OUT,BLOCK_MAX_TEXT}}},
    [GET]={"begin dbms_output.get_line(:s,:n); end;",2,
           {{"S",BLOCK_OUT,BLOCK_MAX_TEXT},{"N",BLOCK_OUT,0}}},
    [PUT]={"begin dbms_output.put_line(:msg); end;",1,{{"MSG",BLOCK_IN,BLOCK_MAX_TEXT}}},
    [ENABLE]={.sql="begin dbms_output.enable(null); end;"}
};

typedef struct {
    int32_t number;
    uint8_t text[UINT16_MAX];
    int16_t number_ind,text_ind;
    uint16_t number_len,text_len,number_rc,text_rc;
} Result;

typedef struct {
    PackageLoopback channel;
    bool wide;
    BlockBindings plans[PLANS];
    Result search,line;
    int32_t last;
    int16_t last_ind;
    uint8_t message[UINT16_MAX];
    uint16_t message_len;
} Client;

static PackageStatus bind_text(Client *client,unsigned kind,uint32_t size) {
    Result *r=kind==SEARCH ? &client->search : &client->line;
    BlockBuffer text={r->text,&r->text_ind,&r->text_len,&r->text_rc,BLOCK_SQLT_STR,size};
    BlockDescriptor descriptor=0;
    return block_bind_by_name(&client->plans[kind],kind==SEARCH ? ":p3" : ":s",&descriptor,text);
}

static PackageStatus prepare_block(Client *client,unsigned kind) {
    PackageLoopback *c=&client->channel;
    BlockBindings *plan=&client->plans[kind];
    const char *sql=statements[kind].sql;
    PackageStatus status=block_bind_prepare(plan,&c->wire,c->session,sql,(uint32_t)strlen(sql),
                                            client->wide);
    if (status!=PACKAGE_OK) return status;
    const BlockDescription *d=block_describe(&plan->plan);
    if (!d || d->count!=statements[kind].count) return PACKAGE_PROTOCOL;
    for (uint32_t i=0;i<d->count;i++) {
        const BlockSlot *actual=&d->slots[i],*expected=&statements[kind].slots[i];
        if (strcmp(actual->name,expected->name) || actual->direction!=expected->direction ||
            actual->width!=expected->width) return PACKAGE_PROTOCOL;
    }
    if (kind==ENABLE) return PACKAGE_OK;
    BlockDescriptor descriptor=0;
    if (kind==PUT) {
        BlockBuffer input={client->message,NULL,&client->message_len,NULL,BLOCK_SQLT_CHR,
                           sizeof(client->message)-client->wide};
        return block_bind_by_name(plan,":msg",&descriptor,input);
    }

    Result *r=kind==SEARCH ? &client->search : &client->line;
    memset(r,0x55,sizeof(*r));
    status=bind_text(client,kind,client->wide ? 26 : 13);
    if (status!=PACKAGE_OK) return status;
    BlockBuffer number={&r->number,&r->number_ind,&r->number_len,&r->number_rc,BLOCK_SQLT_INT,4};
    status=block_bind_by_pos(plan,2,&descriptor,number);
    if (status!=PACKAGE_OK || kind==GET) return status;
    BlockDescriptor first=0;
    BlockBuffer input={&client->last,&client->last_ind,NULL,NULL,BLOCK_SQLT_INT,4};
    return block_bind_by_name(plan,"P1",&first,input);
}

static bool integer(const char *s,int32_t *out) {
    if (!*s || (*s!='-' && (*s<'0' || *s>'9'))) return false;
    char *end;
    errno=0;
    intmax_t n=strtoimax(s,&end,10);
    if (errno || *end || n<INT32_MIN || n>INT32_MAX) return false;
    *out=(int32_t)n;
    return true;
}

static bool valid_result(const Result *r,const Result *before,unsigned unit,uint32_t size) {
    if (r->number_rc || r->text_rc) return false;
    if (r->number_ind==-1) {
        if (r->number_len || r->number!=before->number) return false;
    } else if (r->number_ind || r->number_len!=4) return false;
    if (r->text_ind==-1)
        return !r->text_len && !memcmp(r->text,before->text,sizeof(r->text));
    if (r->text_ind || r->text_len%unit || r->text_len+unit>size) return false;
    for (unsigned i=0;i<unit;i++) if (r->text[r->text_len+i]) return false;
    return true;
}

// An optional size rebinds just the text OUT. Keep both the channel and
// the registration alive on OUT_CAPACITY. Only an explicit command retries.
static PackageStatus pair(Client *client,unsigned kind,const char *size) {
    PackageLoopback *c=&client->channel;
    BlockBindings *plan=&client->plans[kind];
    Result *r=kind==SEARCH ? &client->search : &client->line;
    if (size) {
        int32_t bytes;
        if (!integer(size,&bytes) || bytes<=0) return PACKAGE_INPUT;
        PackageStatus status=bind_text(client,kind,(uint32_t)bytes);
        if (status!=PACKAGE_OK) return status;
    }
    Result before;
    memcpy(&before,r,sizeof(before));
    PackageStatus status=block_bind_execute(plan,&c->wire,c->session);
    if (status!=PACKAGE_OK)
        return memcmp(&before,r,sizeof(before)) ? PACKAGE_PROTOCOL : status;
    const BlockBuffer *text=block_bind_buffer(plan,kind==SEARCH ? 3 : 1);
    if (!text || !valid_result(r,&before,client->wide ? 2 : 1,text->bytes)) return PACKAGE_PROTOCOL;
    if (kind==GET && (r->number_ind || r->number!=(r->text_ind==-1))) return PACKAGE_PROTOCOL;
    printf("%s OK %d %u %" PRId32 " %d %u",kind==SEARCH ? "SEARCH" : "GET_LINE",
           r->number_ind,(unsigned)r->number_len,r->number_ind ? 0 : r->number,
           r->text_ind,(unsigned)r->text_len);
    if (r->text_len) putchar(' ');
    for (unsigned i=0;i<r->text_len;i++) printf("%02x",(unsigned)r->text[i]);
    putchar('\n');
    return PACKAGE_OK;
}

#endif
