// Fixed SELECTs and a bound call on one v12 session. Only the test parent
// may read stdout. It compares the application bytes without logging them.
#include "dictionary-define.h"
#include "package-bind-client.h"
#include "package-dictionary-queries.h"

enum { ROWS=2 };

typedef struct {
    DictionaryAttributes meta;
    uint8_t *data;
    int16_t indicator[ROWS];
    uint16_t length[ROWS],rcode[ROWS],stride;
} Column;

typedef struct {
    DictionaryDefines defs;
    Column columns[MAX_FIELDS];
    uint32_t count;
} Select;

static void clear(Select *s) {
    for (uint32_t i=0;i<s->count;i++) free(s->columns[i].data);
    *s=(Select){0};
}

static void bytes(const uint8_t *data,uint32_t length) {
    printf(" %" PRIu32,length);
    if (length) putchar(' ');
    for (uint32_t i=0;i<length;i++) printf("%02x",(unsigned)data[i]);
}

static PackageStatus open_select(Client *client,Select *s,unsigned kind,const char *sql) {
    DictionaryDefines *defs=&s->defs;
    PackageStatus status=dictionary_define_prepare(defs,&client->channel.wire,sql,strlen(sql),
                                                  &queries[kind].projection,client->wide);
    if (status!=PACKAGE_OK) return status;
    status=dictionary_define_execute(defs,0,DICTIONARY_DESCRIBE_ONLY);
    if (status!=PACKAGE_OK) return status;
    uint32_t count=dictionary_param_count(defs);
    if (!count || count>MAX_FIELDS) return PACKAGE_PROTOCOL;
    s->count=count;
    DictionaryDefineId id={0};
    for (uint32_t i=0;i<count;i++) {
        Column *col=&s->columns[i];
        DictionaryParam *param=dictionary_param_get(defs,i+1);
        const DictionaryAttributes *a=dictionary_param_attributes(defs,param);
        if (!a) {
            dictionary_param_free(&param);
            return PACKAGE_INPUT;
        }
        col->meta=*a;
        dictionary_param_free(&param);
        bool text=col->meta.data_type==SQLT_CHR;
        col->stride=text ? col->meta.data_size+(client->wide ? 2u : 1u) : sizeof(int64_t);
        col->data=malloc(ROWS*col->stride);
        if (!col->data) return PACKAGE_INPUT;
        Buffer b={col->data,col->indicator,col->length,col->rcode,text ? SQLT_STR : SQLT_INT,0};
        status=dictionary_define_by_pos(defs,i+1,&id,b,col->stride,ROWS,0);
        if (status!=PACKAGE_OK) return status;
    }
    status=dictionary_define_execute(defs,0,0);
    if (status!=PACKAGE_OK) return status;
    printf("META %" PRIu32,count);
    for (uint32_t i=0;i<count;i++) {
        DictionaryAttributes *a=&s->columns[i].meta;
        bytes(a->name,a->name_bytes);
    }
    putchar('\n');
    return PACKAGE_OK;
}

static PackageStatus fetch(Select *s,uint32_t limit) {
    DictionaryDefines *defs=&s->defs;
    DictionaryFetch result=dictionary_define_fetch(defs,limit,DICTIONARY_FETCH_NEXT,0,0);
    if (result.status!=PACKAGE_OK) return result.status;
    unsigned unit=defs->wide ? 2 : 1;
    for (uint32_t row=0;row<defs->fetched;row++) {
        for (uint32_t i=0;i<s->count;i++) {
            Column *col=&s->columns[i];
            unsigned n=col->length[row];
            if (col->rcode[row] || n>col->stride) return PACKAGE_PROTOCOL;
            if (col->indicator[row]==-1) {
                if (!col->meta.is_null || n) return PACKAGE_PROTOCOL;
            } else if (col->indicator[row]) return PACKAGE_PROTOCOL;
            else if (col->meta.data_type==SQLT_CHR) {
                if (n%unit || n+unit>col->stride) return PACKAGE_PROTOCOL;
                for (unsigned j=0;j<unit;j++)
                    if (col->data[row*col->stride+n+j]) return PACKAGE_PROTOCOL;
            } else if (n!=sizeof(int64_t)) return PACKAGE_PROTOCOL;
        }
    }
    printf("FETCH %d %" PRIu32 " %" PRIu32,result.rc,defs->fetched,defs->total);
    for (uint32_t row=0;row<defs->fetched;row++) {
        for (uint32_t i=0;i<s->count;i++) {
            Column *col=&s->columns[i];
            printf(" %d",col->indicator[row]);
            bytes(col->data+row*col->stride,col->length[row]);
        }
    }
    putchar('\n');
    return PACKAGE_OK;
}

static PackageStatus command(Client *client,Select *s,const char *line) {
    static const char spec[]="select * from user_source where type='PACKAGE' order by line";
    static const char args[]="select * from user_arguments order by position";
    if (!strcmp(line,"ERRORS")) return open_select(client,s,ERRORS,queries[ERRORS].user);
    if (!strcmp(line,"ARGUMENTS")) return open_select(client,s,ARGUMENTS,args);
    if (!strcmp(line,"BODY")) return open_select(client,s,SOURCE,body_sql);
    if (!strcmp(line,"SPEC")) return open_select(client,s,SOURCE,spec);
    if (!strcmp(line,"FETCH 1")) return fetch(s,1);
    if (!strcmp(line,"FETCH 2")) return fetch(s,2);
    if (!strcmp(line,"SEARCH 4")) {
        client->last=4;
        return pair(client,SEARCH,NULL);
    }

    PackageLoopback *c=&client->channel;
    PackageStatus status=PACKAGE_OK;
    if (!strcmp(line,"EXECUTE")) status=dictionary_define_execute(&s->defs,0,0);
    else if (!strcmp(line,"PREPARE")) status=prepare_block(client,SEARCH);
    else if (!strcmp(line,"RELEASE")) status=block_bind_release(&client->plans[SEARCH],&c->wire,c->session);
    else if (!strcmp(line,"RELEASE_SELECT") || !strcmp(line,"CLOSE")) {
        bool all=!strcmp(line,"CLOSE");
        if (!all || s->defs.plan.id) {
            status=dictionary_define_release(&s->defs);
            if (status==PACKAGE_OK) clear(s);
        }
        if (status==PACKAGE_OK && all && client->plans[SEARCH].plan.id)
            status=block_bind_release(&client->plans[SEARCH],&c->wire,c->session);
    } else return PACKAGE_INPUT;
    if (status==PACKAGE_OK) printf("%s OK\n",line);
    return status;
}

static int commands(Client *client,Select *s) {
    char line[32];
    while (fgets(line,sizeof(line),stdin)) {
        char *end=strchr(line,'\n');
        if (!end) return EXIT_FAILURE;
        *end=0;
        PackageStatus status=command(client,s,line);
        if (status==PACKAGE_REJECTED) {
            // NO_STATEMENT can invalidate the SELECT before an explicit R.
            if (!s->defs.plan.id) clear(s);
            printf("REJECTED %s\n",client->channel.error);
        } else if (status!=PACKAGE_OK) return EXIT_FAILURE;
        if (fflush(stdout) || ferror(stdout) || !client->channel.session) return EXIT_FAILURE;
    }
    return ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    struct stat output;
    if (argc!=3 || !*argv[1] || strspn(argv[1],"0123456789")!=strlen(argv[1]) ||
        (strcmp(argv[2],"cp1251") && strcmp(argv[2],"utf16le")) ||
        fstat(STDOUT_FILENO,&output) || !S_ISFIFO(output.st_mode)) return EXIT_FAILURE;
    unsigned long port=strtoul(argv[1],NULL,10);
    if (!port || port>65535) return EXIT_FAILURE;
    Client client={.wide=!strcmp(argv[2],"utf16le")};
    Select s={0};
    if (package_connect(&client.channel,(uint16_t)port,5000)!=PACKAGE_OK) return EXIT_FAILURE;
    puts("H OK");
    int rc=fflush(stdout) ? EXIT_FAILURE : commands(&client,&s);
    package_disconnect(&client.channel);
    clear(&s);
    return rc;
}
