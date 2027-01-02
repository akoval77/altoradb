// The parent sends SQL and compares application bytes over private pipes.
#include "package-api.h"
#include <errno.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum { ROWS=2, MAX_FIELDS=8, PAIR_CAPACITY=12, RESERVE_CAPACITY=16 };
enum { QUERY, SEARCH, GET, ENABLE, RESERVE, RELEASE_HOLD, INSPECT, SCALAR, PENDING, COMMANDS };

typedef struct {
    int32_t number;
    uint8_t text[2*(RESERVE_CAPACITY+1)]; // widest status, UTF-16LE plus terminator
    int16_t number_ind,text_ind;
    uint16_t number_len,text_len,number_rc,text_rc;
} Pair;

typedef struct {
    PackageAttributes meta;
    uint8_t *data;
    int16_t indicator[ROWS];
    uint16_t length[ROWS],rcode[ROWS],stride;
} Column;

typedef struct {
    Column columns[MAX_FIELDS];
    uint32_t count;
} Select;

// All three stock procedures have two numeric outputs. Only the
// writers have a final text slot. Each plan owns its own live buffers.
typedef struct {
    int32_t input[3],first; // CHANGED for writers, HELD for inspection
    int16_t indicator;
    uint16_t length,rcode;
    Pair result; // FREE and STATUS for writers, NEED for inspection
} StockCall;

typedef struct {
    PackageBindId out,in;
    int64_t key,large;
    int32_t small;
    int16_t indicator[2];
    uint16_t length[2],rcode[2];
    bool wide;
} Scalar;

typedef struct {
    PackageEnvironment *environment; // NULL for the original single-session path
    PackageSession *session;
    PackageCommand *commands[COMMANDS];
    unsigned unit,active;
    Select select;
    int32_t input;
    int16_t input_ind;
    Pair search,line;
    StockCall place,release_hold,inspect;
    Scalar scalar;
} Client;

static void clear(Select *s) {
    for (uint32_t i=0;i<s->count;i++) free(s->columns[i].data);
    *s=(Select){0};
}

static void bytes(const uint8_t *data,uint32_t length) {
    printf(" %" PRIu32,length);
    if (length) putchar(' ');
    for (uint32_t i=0;i<length;i++) printf("%02x",(unsigned)data[i]);
}

static PackageStatus open_select(Client *client) {
    Select *s=&client->select;
    PackageCommand *q=client->commands[QUERY];
    PackageStatus status;
    if (!client->environment) {
        status=package_command_execute(q,client->session,0,PACKAGE_DESCRIBE_ONLY);
        if (status!=PACKAGE_OK) return status;
    }
    uint32_t count=package_command_param_count(q);
    if (!count || count>MAX_FIELDS) return PACKAGE_PROTOCOL;
    s->count=count;
    PackageDefineId id={0};
    for (uint32_t i=0;i<count;i++) {
        Column *col=&s->columns[i];
        PackageParam *param=package_command_param_get(q,i+1);
        const PackageAttributes *a=package_command_param_attributes(q,param);
        if (!a) {
            package_param_free(&param);
            return PACKAGE_INPUT;
        }
        col->meta=*a;
        package_param_free(&param);
        bool text=col->meta.data_type==PACKAGE_SQLT_CHR;
        col->stride=text ? col->meta.data_size+client->unit : sizeof(int64_t);
        col->data=malloc(ROWS*col->stride);
        if (!col->data) return PACKAGE_INPUT;
        PackageBuffer b={col->data,col->indicator,col->length,col->rcode,
                         text ? PACKAGE_SQLT_STR : PACKAGE_SQLT_INT,col->stride};
        status=package_command_define_by_pos(q,i+1,&id,b,ROWS,0);
        if (status!=PACKAGE_OK) return status;
    }
    // In the two-session mode the metadata and all Define registrations
    // predate owner selection. DESCRIBE_ONLY performs the final P.
    if (client->environment) {
        status=package_command_execute(q,client->session,0,PACKAGE_DESCRIBE_ONLY);
        if (status!=PACKAGE_OK) return status;
    }
    status=package_command_execute(q,client->session,0,0);
    if (status!=PACKAGE_OK) return status;
    printf("META %" PRIu32,count);
    for (uint32_t i=0;i<count;i++) {
        PackageAttributes *a=&s->columns[i].meta;
        bytes(a->name,a->name_bytes);
    }
    putchar('\n');
    return PACKAGE_OK;
}

static PackageStatus fetch(Client *client,uint32_t limit) {
    Select *s=&client->select;
    PackageCommand *q=client->commands[QUERY];
    PackageFetch result=package_command_fetch(q,limit,PACKAGE_FETCH_NEXT,0,0);
    if (result.status!=PACKAGE_OK) return result.status;
    unsigned unit=client->unit;
    uint32_t fetched=package_command_rows_fetched(q);
    for (uint32_t row=0;row<fetched;row++) {
        for (uint32_t i=0;i<s->count;i++) {
            Column *col=&s->columns[i];
            unsigned n=col->length[row];
            if (col->rcode[row] || n>col->stride) return PACKAGE_PROTOCOL;
            if (col->indicator[row]==-1) {
                if (!col->meta.is_null || n) return PACKAGE_PROTOCOL;
            } else if (col->indicator[row]) return PACKAGE_PROTOCOL;
            else if (col->meta.data_type==PACKAGE_SQLT_CHR) {
                if (n%unit || n+unit>col->stride) return PACKAGE_PROTOCOL;
                for (unsigned j=0;j<unit;j++)
                    if (col->data[row*col->stride+n+j]) return PACKAGE_PROTOCOL;
            } else if (n!=sizeof(int64_t)) return PACKAGE_PROTOCOL;
        }
    }
    printf("FETCH %d %" PRIu32 " %" PRIu32,result.rc,fetched,package_command_row_count(q));
    for (uint32_t row=0;row<fetched;row++) {
        for (uint32_t i=0;i<s->count;i++) {
            Column *col=&s->columns[i];
            printf(" %d",col->indicator[row]);
            bytes(col->data+row*col->stride,col->length[row]);
        }
    }
    putchar('\n');
    return PACKAGE_OK;
}

static PackageStatus bind_pair(Client *c,unsigned role) {
    PackageCommand *cmd=c->commands[role];
    const PackageBlockDescription *d=package_command_describe(cmd);
    bool search=role==SEARCH;
    if (!d || d->count!=(search ? 3u : 2u)) return PACKAGE_PROTOCOL;
    unsigned t=search ? 2 : 0;
    if (d->slots[1].direction!=PACKAGE_OUT || d->slots[1].width ||
        d->slots[t].direction!=PACKAGE_OUT || d->slots[t].width!=PACKAGE_MAX_TEXT)
        return PACKAGE_PROTOCOL;
    if (search) {
        if (d->slots[0].direction!=PACKAGE_IN || d->slots[0].width) return PACKAGE_PROTOCOL;
        PackageBuffer b={&c->input,&c->input_ind,NULL,NULL,PACKAGE_SQLT_INT,4};
        PackageBindId id=0;
        PackageStatus status=package_command_bind_by_name(cmd,d->slots[0].name,&id,b);
        if (status!=PACKAGE_OK) return status;
    }
    Pair *p=search ? &c->search : &c->line;
    PackageBuffer number={&p->number,&p->number_ind,&p->number_len,&p->number_rc,PACKAGE_SQLT_INT,4};
    PackageBuffer text={p->text,&p->text_ind,&p->text_len,&p->text_rc,PACKAGE_SQLT_STR,(PAIR_CAPACITY+1)*c->unit};
    PackageBindId n=0,str=0;
    PackageStatus status=package_command_bind_by_pos(cmd,2,&n,number);
    if (status!=PACKAGE_OK) return status;
    return package_command_bind_by_name(cmd,d->slots[t].name,&str,text);
}

static bool valid_number(const Pair *p,const Pair *before) {
    if (p->number_rc) return false;
    if (p->number_ind==-1) return !p->number_len && p->number==before->number;
    return !p->number_ind && p->number_len==4;
}

static bool valid_pair(const Pair *p,const Pair *before,unsigned unit,unsigned capacity) {
    if (!valid_number(p,before) || p->text_rc) return false;
    if (p->text_ind==-1) {
        if (p->text_len || memcmp(before->text,p->text,sizeof(p->text))) return false;
    } else {
        if (p->text_ind || p->text_len%unit || p->text_len>capacity*unit) return false;
        for (unsigned i=0;i<unit;i++) if (p->text[p->text_len+i]) return false;
    }
    return true;
}

static void write_pair(const Pair *p) {
    printf(" %d %u %" PRId32 " %d",p->number_ind,(unsigned)p->number_len,
           p->number_ind ? 0 : p->number,p->text_ind);
    bytes(p->text,p->text_len);
    putchar('\n');
}

static PackageStatus pair(Client *c,unsigned role) {
    c->active=role;
    Pair *p=role==SEARCH ? &c->search : &c->line;
    Pair before;
    memcpy(&before,p,sizeof(before));
    PackageStatus status=package_command_execute(c->commands[role],c->session,1,0);
    if (status!=PACKAGE_OK) return memcmp(&before,p,sizeof(before)) ? PACKAGE_PROTOCOL : status;
    if (!valid_pair(p,&before,c->unit,PAIR_CAPACITY)) return PACKAGE_PROTOCOL;
    if (role==GET && (p->number_ind || p->number!=(p->text_ind==-1))) return PACKAGE_PROTOCOL;
    printf("%s OK",role==SEARCH ? "SEARCH" : "GET_LINE");
    write_pair(p);
    return PACKAGE_OK;
}

static StockCall *stock_buffers(Client *c,unsigned role) {
    return role==RESERVE ? &c->place : role==RELEASE_HOLD ? &c->release_hold : &c->inspect;
}

static PackageStatus bind_stock(Client *c,unsigned role) {
    PackageCommand *cmd=c->commands[role];
    const PackageBlockDescription *d=package_command_describe(cmd);
    unsigned inputs=role==RESERVE ? 3 : 2;
    unsigned count=inputs+(role==INSPECT ? 2 : 3);
    if (!d || d->count!=count) return PACKAGE_PROTOCOL;
    StockCall *r=stock_buffers(c,role);
    Pair *p=&r->result;
    PackageBuffer buffers[6];
    for (unsigned i=0;i<inputs;i++)
        buffers[i]=(PackageBuffer){&r->input[i],NULL,NULL,NULL,PACKAGE_SQLT_INT,4};
    buffers[inputs]=(PackageBuffer){&r->first,&r->indicator,&r->length,&r->rcode,PACKAGE_SQLT_INT,4};
    buffers[inputs+1]=(PackageBuffer){&p->number,&p->number_ind,&p->number_len,&p->number_rc,
                                      PACKAGE_SQLT_INT,4};
    if (role!=INSPECT)
        buffers[inputs+2]=(PackageBuffer){p->text,&p->text_ind,&p->text_len,&p->text_rc,
                                          PACKAGE_SQLT_STR,(RESERVE_CAPACITY+1)*c->unit};
    for (unsigned i=0;i<count;i++) {
        bool text=role!=INSPECT && i==count-1;
        if (d->slots[i].direction!=(i<inputs ? PACKAGE_IN : PACKAGE_OUT) ||
            d->slots[i].width!=(text ? PACKAGE_MAX_TEXT : 0u)) return PACKAGE_PROTOCOL;
        PackageBindId id=0;
        PackageStatus status=package_command_bind_by_pos(cmd,i+1,&id,buffers[i]);
        if (status!=PACKAGE_OK) return status;
    }
    return PACKAGE_OK;
}

static PackageStatus stock(Client *c,unsigned role,const char *args) {
    c->active=role;
    StockCall *r=stock_buffers(c,role);
    unsigned inputs=role==RESERVE ? 3 : 2;
    for (unsigned i=0;i<inputs;i++) {
        if (*args<'0' || *args>'9') return PACKAGE_INPUT;
        char *end;
        unsigned long value=strtoul(args,&end,10);
        if (value>INT32_MAX || *end!=(i+1<inputs ? ' ' : '\0')) return PACKAGE_INPUT;
        r->input[i]=(int32_t)value;
        args=end+1;
    }
    StockCall before;
    memcpy(&before,r,sizeof(before));
    PackageStatus status=package_command_execute(c->commands[role],c->session,1,PACKAGE_DEFAULT);
    if (status!=PACKAGE_OK) return memcmp(&before,r,sizeof(before)) ? PACKAGE_PROTOCOL : status;
    if (r->indicator || r->length!=4 || r->rcode) return PACKAGE_PROTOCOL;
    Pair *p=&r->result;
    if (role==INSPECT) {
        if (!valid_number(p,&before.result)) return PACKAGE_PROTOCOL;
        printf("INSPECT OK 0 4 %" PRId32 " %d %u %" PRId32 "\n",r->first,
               p->number_ind,(unsigned)p->number_len,p->number_ind ? 0 : p->number);
    } else {
        if (!valid_pair(p,&before.result,c->unit,RESERVE_CAPACITY)) return PACKAGE_PROTOCOL;
        printf("%s OK 0 4 %" PRId32,role==RESERVE ? "PLACE" : "RELEASE_HOLD",r->first);
        write_pair(p);
    }
    return PACKAGE_OK;
}

// P1 is always the result. Widen only its registration, never prepare
// again or execute implicitly. Each client keeps its own descriptors.
static PackageStatus scalar_out(Client *c,bool wide) {
    Scalar *s=&c->scalar;
    PackageCommand *cmd=c->commands[SCALAR];
    if (!cmd || (wide && (!s->out || s->wide))) return PACKAGE_INPUT;
    PackageBuffer b={wide ? (void *)&s->large : (void *)&s->small,
                     s->indicator,s->length,s->rcode,PACKAGE_SQLT_INT,wide ? 8u : 4u};
    PackageBindId id=s->out;
    PackageStatus status=package_command_bind_by_pos(cmd,1,&id,b);
    if (status!=PACKAGE_OK) return status;
    if (!id || (wide && id!=s->out)) return PACKAGE_PROTOCOL;
    s->out=id;
    s->wide=wide;
    return PACKAGE_OK;
}

static PackageStatus bind_scalar(Client *c) {
    PackageCommand *cmd=c->commands[SCALAR];
    const PackageBlockDescription *d=package_command_describe(cmd);
    if (!d || d->count!=2 || d->slots[0].direction!=PACKAGE_OUT ||
        d->slots[1].direction!=PACKAGE_IN || d->slots[0].width || d->slots[1].width ||
        strcmp(d->slots[0].name,"P1") || strcmp(d->slots[1].name,"P2")) return PACKAGE_PROTOCOL;
    Scalar *s=&c->scalar;
    *s=(Scalar){.large=-1,.small=-2,.indicator={-1,0}};
    PackageStatus status=scalar_out(c,false);
    if (status!=PACKAGE_OK) return status;
    PackageBuffer input={&s->key,s->indicator+1,s->length+1,s->rcode+1,PACKAGE_SQLT_INT,8};
    status=package_command_bind_by_name(cmd,":p2",&s->in,input);
    if (status!=PACKAGE_OK) return status;
    if (!s->in || s->in==s->out) return PACKAGE_PROTOCOL;
    puts("SCALAR OK");
    return PACKAGE_OK;
}

static PackageStatus execute_scalar(Client *c,const char *arg) {
    c->active=SCALAR;
    Scalar *s=&c->scalar;
    if (!strcmp(arg,"NULL")) {
        s->indicator[1]=-1;
        s->length[1]=0;
    } else {
        const char *digits=arg+(*arg=='-');
        if (*digits<'0' || *digits>'9') return PACKAGE_INPUT;
        char *end;
        errno=0;
        intmax_t key=strtoimax(arg,&end,10);
        if (*end || errno || key<INT64_MIN || key>INT64_MAX) return PACKAGE_INPUT;
        s->key=(int64_t)key;
        s->indicator[1]=0;
        s->length[1]=8;
    }
    s->rcode[0]=s->rcode[1]=UINT16_MAX;
    Scalar before;
    memcpy(&before,s,sizeof(before));
    PackageStatus status=package_command_execute(c->commands[SCALAR],c->session,1,PACKAGE_DEFAULT);
    if (status!=PACKAGE_OK) return memcmp(&before,s,sizeof(before)) ? PACKAGE_PROTOCOL : status;
    if (s->rcode[0] || s->rcode[1] || s->key!=before.key ||
        s->indicator[1]!=before.indicator[1] || s->length[1]!=before.length[1] ||
        (s->wide ? s->small!=before.small : s->large!=before.large)) return PACKAGE_PROTOCOL;
    if (s->indicator[0]==-1) {
        if (s->length[0] || s->small!=before.small || s->large!=before.large) return PACKAGE_PROTOCOL;
    } else if (s->indicator[0] || s->length[0]!=(s->wide ? 8 : 4)) return PACKAGE_PROTOCOL;
    printf("SCALAR OK %d %u %u",s->indicator[0],(unsigned)s->length[0],(unsigned)s->rcode[0]);
    if (!s->indicator[0]) printf(" %" PRId64,s->wide ? s->large : (int64_t)s->small);
    putchar('\n');
    return PACKAGE_OK;
}

// The library chooses the statement kind. Keep separate handles so a
// publication or call can run while the parent is reading a snapshot.
static PackageStatus submit(Client *c,const void *sql,size_t length,unsigned block_role) {
    c->active=PENDING;
    PackageCommand **pending=&c->commands[PENDING];
    if (!*pending) {
        PackageStatus status=c->environment ? package_environment_command(c->environment,pending)
                                            : package_command_create(c->session,pending);
        if (status!=PACKAGE_OK) return status;
    }
    PackageCommand *cmd=*pending;
    PackageStatus status=package_command_prepare(cmd,sql,length);
    if (status!=PACKAGE_OK) return status;
    PackageKind kind=package_command_kind(cmd);
    if (block_role==SCALAR && kind!=PACKAGE_BLOCK) return PACKAGE_INPUT;
    if (kind==PACKAGE_DDL) {
        status=package_command_execute(cmd,c->session,1,0);
        if (status!=PACKAGE_OK) return status;
        PackageResult r=package_command_result(cmd);
        printf("%s ",r.part==PACKAGE_BODY ? "BODY" : "SPECIFICATION");
        if (r.invalid) printf("INVALID %s %" PRIu32 " %" PRIu32 "\n",r.code,r.line,r.column);
        else puts("VALID");
        return package_command_free(pending);
    }
    unsigned role=kind==PACKAGE_SELECT ? QUERY : block_role;
    if (c->commands[role]) return PACKAGE_INPUT;
    c->active=role;
    c->commands[role]=cmd;
    *pending=NULL;
    if (role==QUERY) return open_select(c);
    if (role==ENABLE) return PACKAGE_OK;
    if (role==SCALAR) return bind_scalar(c);
    if (role==RESERVE || role==RELEASE_HOLD || role==INSPECT) return bind_stock(c,role);
    status=bind_pair(c,role);
    if (status==PACKAGE_OK && role==SEARCH) puts("PREPARE OK");
    return status;
}

// Compatibility commands contain only ASCII. New SQL arrives already
// encoded in the session profile and can contain CRLF and zero bytes.
static PackageStatus fixed(Client *c,const char *sql,unsigned role) {
    uint8_t text[256]={0};
    size_t n=strlen(sql);
    if (n>sizeof(text)/c->unit) return PACKAGE_INPUT;
    for (size_t i=0;i<n;i++) text[i*c->unit]=(uint8_t)sql[i];
    return submit(c,text,n*c->unit,role);
}

static PackageStatus release(Client *c,unsigned role) {
    c->active=role;
    PackageStatus status=package_command_free(&c->commands[role]);
    if (role==QUERY && status==PACKAGE_OK) clear(&c->select);
    return status;
}

static PackageStatus release_all(Client *c) {
    for (unsigned i=0;i<COMMANDS;i++) {
        if (!c->commands[i]) continue;
        PackageStatus status=release(c,i);
        if (status!=PACKAGE_OK) return status;
    }
    return PACKAGE_OK;
}

static PackageStatus command(Client *c,const char *line) {
    bool scalar=c->environment && !strncmp(line,"SCALAR ",7);
    if (scalar || !strncmp(line,"SQL ",4)) {
        const char *size=line+(scalar ? 7 : 4);
        if (strspn(size,"0123456789")!=strlen(size)) return PACKAGE_INPUT;
        unsigned long n=strtoul(size,NULL,10);
        if (!n || n>65536*c->unit) return PACKAGE_INPUT;
        uint8_t *sql=malloc(n);
        if (!sql) return PACKAGE_INPUT;
        PackageStatus status=fread(sql,1,n,stdin)==n ? submit(c,sql,n,scalar ? SCALAR : SEARCH) : PACKAGE_INPUT;
        free(sql);
        return status;
    }
    if (!strcmp(line,"ERRORS")) return fixed(c,"select * from user_errors",QUERY);
    if (!strcmp(line,"ARGUMENTS")) return fixed(c,"select * from user_arguments order by position",QUERY);
    if (!strcmp(line,"BODY"))
        return fixed(c,"select * from user_source where type='PACKAGE BODY' order by line",QUERY);
    if (!strcmp(line,"SPEC"))
        return fixed(c,"select * from user_source where type='PACKAGE' order by line",QUERY);
    if (!strcmp(line,"PREPARE"))
        return fixed(c,"begin altora.stock_search.first_available(:p1,:p2,:p3); end;",SEARCH);
    if (!strcmp(line,"SEARCH 4") || !strcmp(line,"SEARCH 2") || !strcmp(line,"SEARCH NULL")) {
        c->input_ind=line[7]=='N' ? -1 : 0;
        c->input=c->input_ind ? 0 : line[7]-'0';
        return pair(c,SEARCH);
    }
    PackageStatus status=PACKAGE_OK;
    c->active=QUERY;
    if (!strcmp(line,"FETCH 1")) return fetch(c,1);
    if (!strcmp(line,"FETCH 2")) return fetch(c,2);
    if (!strcmp(line,"EXECUTE")) status=package_command_execute(c->commands[QUERY],c->session,0,0);
    else if (!strcmp(line,"ENABLE")) {
        if (!c->commands[ENABLE]) status=fixed(c,"begin dbms_output.enable(null); end;",ENABLE);
        if (status!=PACKAGE_OK) return status;
        c->active=ENABLE;
        status=package_command_execute(c->commands[ENABLE],c->session,1,0);
    } else if (!strcmp(line,"GET_LINE")) {
        if (!c->commands[GET]) status=fixed(c,"begin dbms_output.get_line(:s,:n); end;",GET);
        return status==PACKAGE_OK ? pair(c,GET) : status;
    } else if (!strcmp(line,"RELEASE")) status=release(c,SEARCH);
    else if (!strcmp(line,"RELEASE_SELECT")) status=release(c,QUERY);
    else if (!strcmp(line,"CLOSE")) status=release_all(c);
    else return PACKAGE_INPUT;
    if (status==PACKAGE_OK) printf("%s OK\n",line);
    return status;
}

// Exercise the public Execute API even for deliberately invalid calls.
// Keep the original output bytes, lengths, indicators and return codes.
static PackageStatus reject_search(Client *b,PackageSession *session,unsigned mode) {
    Pair before;
    memcpy(&before,&b->search,sizeof(before));
    b->input=4;
    b->input_ind=0;
    PackageStatus status=package_command_execute(b->commands[SEARCH],session,1,mode);
    if (status!=PACKAGE_INPUT || memcmp(&before,&b->search,sizeof(before))) return PACKAGE_PROTOCOL;
    return PACKAGE_OK;
}

static PackageStatus end_b(Client *b,bool reopen) {
    PackageCommand *old=b->commands[reopen ? SEARCH : RESERVE];
    if (package_command_kind(old)!=PACKAGE_BLOCK) return PACKAGE_INPUT;
    // Close the live channel first. DROP_B must not issue any DDL or T.
    if (package_environment_end(b->environment,&b->session)!=PACKAGE_OK) return PACKAGE_PROTOCOL;
    if (reopen && package_environment_open(b->environment,&b->session)!=PACKAGE_OK)
        return PACKAGE_TRANSPORT;
    if (package_command_kind(old)!=PACKAGE_NONE) return PACKAGE_PROTOCOL;
    if (reopen && reject_search(b,b->session,PACKAGE_DEFAULT)!=PACKAGE_OK) return PACKAGE_PROTOCOL;
    if (release_all(b)!=PACKAGE_OK) return PACKAGE_PROTOCOL;
    *b=(Client){.environment=b->environment,.unit=b->unit,.session=b->session};
    return PACKAGE_OK;
}

// T has its own result. Never report a previous command's diagnostic.
static PackageStatus tx_result(PackageTxResult result) {
    if (result.uncertain) return PACKAGE_PROTOCOL;
    if (result.status==PACKAGE_OK && !result.code[0]) puts("TX OK");
    else if (result.status==PACKAGE_REJECTED && result.code[0])
        printf("TX REJECTED %s\n",result.code);
    else return PACKAGE_PROTOCOL;
    return PACKAGE_OK;
}

#ifdef PACKAGE_LOSS_TEST
int package_test_lose_commit(PackageSession *session);
#endif

static PackageStatus session_command(Client *clients,Client **current,const char *line) {
    Client *a=clients,*b=clients+1,*c=*current;
    PackageStatus status=PACKAGE_OK;
    if (!strcmp(line,"USE A") || !strcmp(line,"USE B")) {
        *current=line[4]=='A' ? a : b;
        if (!(*current)->session) return PACKAGE_INPUT;
    } else if (!c->session) return PACKAGE_INPUT;
#ifdef PACKAGE_LOSS_TEST
    else if (c==a && !strcmp(line,"COMMIT_LOST")) {
        if (!package_test_lose_commit(c->session)) return PACKAGE_PROTOCOL;
        puts("TX UNKNOWN");
        return PACKAGE_OK;
    }
#endif
    else if (!strncmp(line,"SCALAR_EXEC ",12)) return execute_scalar(c,line+12);
    else if (!strcmp(line,"SCALAR_WIDE")) status=scalar_out(c,true);
    else if (!strcmp(line,"RELEASE_SCALAR")) status=release(c,SCALAR);
    else if (!strcmp(line,"COMMIT")) return tx_result(package_session_commit(c->session));
    else if (!strcmp(line,"ROLLBACK")) return tx_result(package_session_rollback(c->session));
    else if (!strncmp(line,"SAVEPOINT ",10))
        return tx_result(package_session_savepoint(c->session,line+10,strlen(line+10)));
    else if (!strncmp(line,"ROLLBACK TO ",12))
        return tx_result(package_session_rollback_to(c->session,line+12,strlen(line+12)));
    else if (c==b && (!strcmp(line,"INVALID_A") || !strcmp(line,"OWNER_A"))) {
        if (package_command_kind(b->commands[SEARCH])!=PACKAGE_BLOCK) return PACKAGE_INPUT;
        status=reject_search(b,a->session,!strcmp(line,"INVALID_A") ? PACKAGE_DESCRIBE_ONLY : PACKAGE_DEFAULT);
    } else if (c==b && (!strcmp(line,"RELOGIN_B") || !strcmp(line,"DROP_B"))) {
        status=end_b(b,!strcmp(line,"RELOGIN_B"));
    } else if (!strcmp(line,"RESERVE")) {
        status=fixed(c,"begin altora.reserve_api.place(:p1,:p2,:p3,:p4,:p5,:p6); end;",RESERVE);
    } else if (!strcmp(line,"PREPARE_RELEASE")) {
        status=fixed(c,"begin altora.reserve_api.release_hold(:p1,:p2,:p3,:p4,:p5); end;",RELEASE_HOLD);
    } else if (!strcmp(line,"PREPARE_INSPECT")) {
        status=fixed(c,"begin altora.reserve_view.inspect(:p1,:p2,:p3,:p4); end;",INSPECT);
    } else if (!strncmp(line,"PLACE ",6)) return stock(c,RESERVE,line+6);
    else if (!strncmp(line,"RELEASE_HOLD ",13)) return stock(c,RELEASE_HOLD,line+13);
    else if (!strncmp(line,"INSPECT ",8)) return stock(c,INSPECT,line+8);
    else return command(c,line);
    if (status==PACKAGE_OK) printf("%s OK\n",line);
    return status;
}

static int commands(Client *clients) {
    Client *c=clients;
    char line[sizeof("ROLLBACK TO \n")+PACKAGE_MAX_NAME];
    _Static_assert(sizeof(line)>=sizeof("PLACE 2147483647 2147483647 2147483647\n"),"PLACE capacity");
    while (fgets(line,sizeof(line),stdin)) {
        char *end=strchr(line,'\n');
        if (!end) return EXIT_FAILURE;
        *end=0;
        if (c->environment && !strcmp(line,"CLOSE")) {
            if (release_all(clients)!=PACKAGE_OK || release_all(clients+1)!=PACKAGE_OK)
                return EXIT_FAILURE;
            package_environment_close(&clients->environment);
            puts("CLOSE OK");
            if (fflush(stdout) || ferror(stdout) || fgetc(stdin)!=EOF) return EXIT_FAILURE;
            return ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
        }
        PackageStatus status=c->environment ? session_command(clients,&c,line) : command(c,line);
        if (status==PACKAGE_REJECTED) {
            PackageCommand *cmd=c->commands[c->active];
            PackageResult r=package_command_result(cmd);
            printf("REJECTED %s\n",r.code);
            if (package_command_kind(cmd)==PACKAGE_NONE && release(c,c->active)!=PACKAGE_OK)
                return EXIT_FAILURE;
        } else if (status!=PACKAGE_OK) return EXIT_FAILURE;
        if (fflush(stdout) || ferror(stdout)) return EXIT_FAILURE;
    }
    return ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    struct stat input,output;
    bool sessions=argc==4 && !strcmp(argv[3],"sessions");
    if ((argc!=3 && !sessions) || !*argv[1] || strspn(argv[1],"0123456789")!=strlen(argv[1]) ||
        (strcmp(argv[2],"cp1251") && strcmp(argv[2],"utf16le")) ||
        fstat(STDIN_FILENO,&input) || !S_ISFIFO(input.st_mode) ||
        fstat(STDOUT_FILENO,&output) || !S_ISFIFO(output.st_mode)) return EXIT_FAILURE;
    unsigned long port=strtoul(argv[1],NULL,10);
    if (!port || port>65535) return EXIT_FAILURE;
    unsigned unit=!strcmp(argv[2],"utf16le") ? 2u : 1u;
    PackageProfile profile=unit==2 ? PACKAGE_UTF16LE : PACKAGE_CP1251;
    Client clients[2]={{.unit=unit},{.unit=unit}};
    Client *a=clients,*b=clients+1;
    if (sessions) {
        if (package_environment_create(&a->environment,(uint16_t)port,5000,profile)!=PACKAGE_OK)
            return EXIT_FAILURE;
        b->environment=a->environment;
        if (package_environment_open(a->environment,&a->session)!=PACKAGE_OK ||
            package_environment_open(b->environment,&b->session)!=PACKAGE_OK) {
            package_environment_close(&a->environment);
            return EXIT_FAILURE;
        }
    } else if (package_session_open(&a->session,(uint16_t)port,5000,profile)!=PACKAGE_OK)
        return EXIT_FAILURE;
    puts("H OK");
    int rc=fflush(stdout) ? EXIT_FAILURE : commands(clients);
    if (sessions) package_environment_close(&a->environment);
    else package_session_close(&a->session);
    for (unsigned i=0;i<(sessions ? 2u : 1u);i++) {
        if (release_all(&clients[i])!=PACKAGE_OK) rc=EXIT_FAILURE;
        clear(&clients[i].select);
    }
    return rc;
}
