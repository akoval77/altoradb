// Fixed synthetic calls over one v12 channel. stdout is a private pipe
// to the test parent. Never copy commands or application bytes to a log.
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

static const char query[]="select * from user_arguments where package_name='STOCK_SEARCH' "
                          "order by position";
#define TEXT(name,width) {name,DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,width}
static const DictionaryDescription projection={8,{
    TEXT("SCHEMA_NAME",30),TEXT("PACKAGE_NAME",30),TEXT("OBJECT_NAME",30),
    TEXT("ARGUMENT_NAME",30),{"POSITION",DICTIONARY_NUMBER,DICTIONARY_REQUIRED,19,0,8},
    TEXT("IN_OUT",6),TEXT("DATA_TYPE",8),{"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}
}};
#undef TEXT

static bool is(const DictionaryCell *cell,const char *value) {
    return cell->length==strlen(value) && !memcmp(cell->text,value,cell->length);
}

static PackageStatus check_arguments(DictionaryPlan *plan) {
    static const char *names[]={"P_LAST","P_ID","P_STATUS"};
    unsigned position=0;
    while (!plan->exhausted) {
        PackageStatus status=dictionary_fetch(plan,dictionary_limit(plan));
        if (status!=PACKAGE_OK) return status;
        const DictionaryBatch *batch=dictionary_batch(plan);
        for (uint32_t i=0;i<batch->count;i++) {
            const DictionaryCell *row=batch->cells+i*projection.count;
            if (!is(row,"ALTORA") || !is(row+1,"STOCK_SEARCH") || !is(row+2,"FIRST_AVAILABLE"))
                continue;
            if (position>=3 || row[4].number!=position+1 || !is(row+3,names[position]))
                return PACKAGE_PROTOCOL;
            const BlockSlot *slot=&statements[SEARCH].slots[position++];
            if (!is(row+5,slot->direction==BLOCK_IN ? "IN" : "OUT")) return PACKAGE_PROTOCOL;
            if (slot->width) {
                if (!is(row+6,"VARCHAR2") || row[7].tag!=DICTIONARY_NUMBER || row[7].number!=16)
                    return PACKAGE_PROTOCOL;
            } else if (!is(row+6,"NUMBER") || row[7].tag!=DICTIONARY_NULL) return PACKAGE_PROTOCOL;
        }
    }
    return position==3 ? PACKAGE_OK : PACKAGE_PROTOCOL;
}

// Keep the dictionary plan live through P of the call. The two statements
// share an ID space. Only the SELECT has a cursor, closed independently.
static PackageStatus signature(Client *client,bool prepare) {
    PackageLoopback *c=&client->channel;
    DictionaryPlan plan={0};
    PackageStatus status=dictionary_prepare(&plan,&c->wire,query,sizeof(query)-1,&projection);
    if (status==PACKAGE_OK) status=dictionary_execute(&plan);
    if (status==PACKAGE_OK) status=check_arguments(&plan);
    if (status==PACKAGE_OK) status=dictionary_close_cursor(&plan);
    if (status==PACKAGE_OK && prepare) status=prepare_block(client,SEARCH);
    if (plan.id && (status==PACKAGE_OK || status==PACKAGE_REJECTED)) {
        char code[PACKAGE_CODE_MAX+1];
        strcpy(code,c->error);
        PackageStatus release=dictionary_release(&plan);
        if (release!=PACKAGE_OK) status=release;
        else strcpy(c->error,code);
    }
    if (plan.id) package_disconnect(c); // Never outlive the stack plan.
    if (status==PACKAGE_OK) puts(prepare ? "PREPARE OK 32767" : "SIGNATURE OK 3");
    return status;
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

static bool message(Client *client,const char *hex) {
    static const char digits[]="0123456789abcdef";
    size_t n=strlen(hex);
    if (n%2 || n/2>sizeof(client->message) || (client->wide && n%4)) return false;
    for (size_t i=0;i<n;i+=2) {
        const char *hi=strchr(digits,hex[i]),*lo=strchr(digits,hex[i+1]);
        if (!hi || !lo) return false;
        client->message[i/2]=(uint8_t)((hi-digits)*16+(lo-digits));
    }
    client->message_len=(uint16_t)(n/2);
    return true;
}

static PackageStatus command(Client *client,char *line) {
    PackageLoopback *c=&client->channel;
    PackageStatus status=PACKAGE_OK;
    if (!strcmp(line,"SIGNATURE")) return signature(client,false);
    if (!strcmp(line,"PREPARE")) {
        if (client->plans[SEARCH].plan.id) return PACKAGE_INPUT;
        return signature(client,true);
    }
    if (!strncmp(line,"SEARCH ",7)) {
        char *last=line+7,*size=strchr(last,' ');
        if (size) *size++=0;
        client->last_ind=!strcmp(last,"NULL") ? -1 : 0;
        if (!client->last_ind && !integer(last,&client->last)) return PACKAGE_INPUT;
        return pair(client,SEARCH,size);
    }
    if (!strcmp(line,"RELEASE") || !strcmp(line,"CLOSE")) {
        bool all=!strcmp(line,"CLOSE");
        for (unsigned i=0;i<(all ? PLANS : 1);i++) {
            if (all && !client->plans[i].plan.id) continue;
            status=block_bind_release(&client->plans[i],&c->wire,c->session);
            if (status!=PACKAGE_OK) return status;
        }
    } else if (!strcmp(line,"ROLLBACK")) {
        status=package_rollback(c);
    } else {
        unsigned kind;
        if (!strcmp(line,"ENABLE")) kind=ENABLE;
        else if (!strcmp(line,"GET_LINE") || !strncmp(line,"GET_LINE ",9)) kind=GET;
        else if (!strcmp(line,"PUT_LINE") || !strncmp(line,"PUT_LINE ",9)) {
            if (!message(client,line[8] ? line+9 : "")) return PACKAGE_INPUT;
            kind=PUT;
        } else return PACKAGE_INPUT;
        BlockBindings *plan=&client->plans[kind];
        if (!plan->plan.id) status=prepare_block(client,kind);
        if (status!=PACKAGE_OK) return status;
        if (kind==GET) return pair(client,GET,line[8] ? line+9 : NULL);
        status=block_bind_execute(plan,&c->wire,c->session);
        if (kind==PUT) line="PUT_LINE";
    }
    if (status==PACKAGE_OK) printf("%s OK\n",line);
    return status;
}

static int commands(Client *client) {
    char line[10+2*UINT16_MAX];
    size_t length=0;
    int ch;
    while ((ch=getchar())!=EOF) {
        if (ch!='\n') {
            if (!ch || length==sizeof(line)-1) return EXIT_FAILURE;
            line[length++]=(char)ch;
            continue;
        }
        line[length]=0;
        length=0;
        PackageStatus status=command(client,line);
        if (status==PACKAGE_REJECTED) printf("REJECTED %s\n",client->channel.error);
        else if (status==PACKAGE_INPUT) puts("INPUT");
        else if (status==PACKAGE_OUTPUT) puts("OUTPUT");
        else if (status!=PACKAGE_OK) {
            puts(status==PACKAGE_TRANSPORT ? "TRANSPORT" : "PROTOCOL");
            return EXIT_FAILURE;
        }
        if (fflush(stdout) || ferror(stdout) || !client->channel.session) return EXIT_FAILURE;
    }
    return length || ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    struct stat output;
    if (argc!=3 || !*argv[1] || strspn(argv[1],"0123456789")!=strlen(argv[1]) ||
        (strcmp(argv[2],"cp1251") && strcmp(argv[2],"utf16le")) ||
        fstat(STDOUT_FILENO,&output) || !S_ISFIFO(output.st_mode)) return EXIT_FAILURE;
    unsigned long port=strtoul(argv[1],NULL,10);
    if (!port || port>65535) return EXIT_FAILURE;
    Client client={.wide=!strcmp(argv[2],"utf16le")};
    PackageStatus status=package_connect(&client.channel,(uint16_t)port,5000);
    if (status!=PACKAGE_OK) {
        puts(status==PACKAGE_BAD_VERSION ? "H BAD_VERSION" : "H ERROR");
        return EXIT_FAILURE;
    }
    puts("H OK");
    int rc=fflush(stdout) ? EXIT_FAILURE : commands(&client);
    package_disconnect(&client.channel);
    return rc;
}
