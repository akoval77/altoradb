// Fixed diagnostic SELECTs on one v12 connection. stdout is a private pipe
// to the test parent, never a log. Publish only complete, checked results.
#include "package-loopback.h"
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum { OBJECTS, SOURCE, ERRORS, PROCEDURES, ARGUMENTS, OBJECT_TYPE };
enum { SOURCE_BYTES=65536, MAX_FIELDS=8 };

typedef struct {
    const char *name,*user,*all;
    DictionaryDescription projection;
} Query;

#define TEXT(name,width) {name,DICTIONARY_TEXT,DICTIONARY_REQUIRED,0,0,width}
#define NUMBER(name) {name,DICTIONARY_NUMBER,DICTIONARY_REQUIRED,19,0,8}
static const Query queries[]={
    [OBJECTS]={"OBJECTS",
        "select schema_name,object_name,object_type,status from user_objects order by object_type",
        "select owner,object_name,object_type,status from sys.all_objects order by object_type",
        {4,{TEXT("SCHEMA_NAME",30),TEXT("OBJECT_NAME",30),TEXT("OBJECT_TYPE",12),TEXT("STATUS",7)}}},
    [SOURCE]={"SOURCE",
        "select * from user_source where name='STOCK_SEARCH'",
        "select * from sys.all_source where name='STOCK_SEARCH'",
        {6,{TEXT("SCHEMA_NAME",30),TEXT("NAME",30),TEXT("TYPE",12),
            NUMBER("LINE"),NUMBER("PIECE"),TEXT("TEXT",4000)}}},
    [ERRORS]={"ERRORS","select * from user_errors","select * from sys.all_errors",
        {6,{TEXT("SCHEMA_NAME",30),TEXT("NAME",30),TEXT("TYPE",12),
            NUMBER("LINE"),NUMBER("POSITION"),TEXT("TEXT",64)}}},
    [PROCEDURES]={"PROCEDURES","select * from user_procedures order by procedure_name",
        "select * from sys.all_procedures order by procedure_name",
        {3,{TEXT("SCHEMA_NAME",30),TEXT("OBJECT_NAME",30),TEXT("PROCEDURE_NAME",30)}}},
    [ARGUMENTS]={"ARGUMENTS","select * from user_arguments","select * from sys.all_arguments",
        {8,{TEXT("SCHEMA_NAME",30),TEXT("PACKAGE_NAME",30),TEXT("OBJECT_NAME",30),
            TEXT("ARGUMENT_NAME",30),NUMBER("POSITION"),TEXT("IN_OUT",6),TEXT("DATA_TYPE",8),
            {"DATA_LENGTH",DICTIONARY_NUMBER,DICTIONARY_NULLABLE,19,0,8}}}},
    [OBJECT_TYPE]={"OBJECT_TYPE","select object_type from user_objects",NULL,
        {1,{TEXT("OBJECT_TYPE",5)}}}
};
#undef TEXT
#undef NUMBER

typedef struct {
    DictionaryCell cell[MAX_FIELDS];
    char data[];
} Row;

typedef struct {
    Row **rows;
    size_t count,capacity;
    uint32_t bytes[2];
} Table;

static void clear(Table *table) {
    for (size_t i=0;i<table->count;i++) free(table->rows[i]);
    free(table->rows);
    *table=(Table){0};
}

// Copy text out of the batch before the next F. At most 8 fields per row,
// bounded by the checked wire widths or one assembled source part.
static PackageStatus append(Table *table,const DictionaryCell *cells,uint32_t count) {
    if (table->count==table->capacity) {
        size_t capacity=table->capacity ? table->capacity*2 : 16;
        Row **rows=realloc(table->rows,capacity*sizeof(*rows));
        if (!rows) return PACKAGE_INPUT;
        table->rows=rows;
        table->capacity=capacity;
    }
    size_t size=0;
    for (uint32_t i=0;i<count;i++) size+=cells[i].length;
    Row *row=malloc(sizeof(*row)+size);
    if (!row) return PACKAGE_INPUT;
    char *p=row->data;
    for (uint32_t i=0;i<count;i++) {
        row->cell[i]=cells[i];
        if (cells[i].tag==DICTIONARY_TEXT) {
            memcpy(p,cells[i].text,cells[i].length);
            row->cell[i].text=p;
            p+=cells[i].length;
        }
    }
    table->rows[table->count++]=row;
    return PACKAGE_OK;
}

static int is(const DictionaryCell *c,const char *value) {
    return c->length==strlen(value) && !memcmp(c->text,value,c->length);
}

static PackageStatus collect(Table *table,unsigned kind,const DictionaryCell *c) {
    if (kind!=OBJECT_TYPE) {
        if (!is(c,"ALTORA")) return PACKAGE_OK;
        // PROCEDURES.OBJECT_NAME and ARGUMENTS.PACKAGE_NAME both occupy slot 1.
        if (kind!=OBJECTS && !is(c+1,"STOCK_SEARCH")) return PACKAGE_OK;
    }
    if (kind==SOURCE || kind==ERRORS) {
        int body=is(c+2,"PACKAGE BODY");
        if ((!body && !is(c+2,"PACKAGE")) || c[3].number<1 || c[4].number<1)
            return PACKAGE_PROTOCOL;
        if (kind==SOURCE) {
            if (!c[5].length || c[5].length>SOURCE_BYTES-table->bytes[body])
                return PACKAGE_PROTOCOL;
            table->bytes[body]+=c[5].length;
        } else if (!package_code_valid((const uint8_t *)c[5].text,c[5].length)) {
            return PACKAGE_PROTOCOL;
        }
    } else if (kind==ARGUMENTS) {
        if (c[4].number<1 || (!is(c+5,"IN") && !is(c+5,"OUT") && !is(c+5,"IN OUT")))
            return PACKAGE_PROTOCOL;
        if (is(c+6,"NUMBER")) {
            if (c[7].tag!=DICTIONARY_NULL) return PACKAGE_PROTOCOL;
        } else if (!is(c+6,"VARCHAR2") || c[7].tag!=DICTIONARY_NUMBER || c[7].number<1) {
            return PACKAGE_PROTOCOL;
        }
    } else if (kind==OBJECTS && !is(c+3,"VALID") && !is(c+3,"INVALID")) {
        return PACKAGE_PROTOCOL;
    }
    return append(table,c,queries[kind].projection.count);
}

static int compare(int64_t a,int64_t b) {
    return (a>b)-(a<b);
}

// After schema/package filtering the group key is TYPE (source and
// diagnostics) or OBJECT_NAME (arguments). A procedure owns its positions.
static int group(const DictionaryCell *a,const DictionaryCell *b) {
    uint32_t n=a[2].length<b[2].length ? a[2].length : b[2].length;
    int order=memcmp(a[2].text,b[2].text,n);
    return order ? order : compare(a[2].length,b[2].length);
}

static int coordinates(const void *left,const void *right) {
    const DictionaryCell *a=(*(Row *const *)left)->cell,*b=(*(Row *const *)right)->cell;
    int order=group(a,b);
    if (!order && a[3].tag==DICTIONARY_NUMBER) order=compare(a[3].number,b[3].number);
    return order ? order : compare(a[4].number,b[4].number);
}

static PackageStatus assemble(const Table *pieces,Table *parts) {
    char text[SOURCE_BYTES];
    size_t i=0;
    while (i<pieces->count) {
        const DictionaryCell *first=pieces->rows[i]->cell;
        uint32_t size=0,line=0,piece=0;
        while (i<pieces->count) {
            const DictionaryCell *c=pieces->rows[i]->cell;
            if (group(first,c)) break;
            if (c[3].number==line+1) {
                ++line;
                piece=0;
            }
            if (c[3].number!=line || c[4].number!=++piece) return PACKAGE_PROTOCOL;
            memcpy(text+size,c[5].text,c[5].length);
            size+=c[5].length;
            ++i;
        }
        DictionaryCell row[]={first[0],first[1],first[2],
                              {.tag=DICTIONARY_TEXT,.text=text,.length=size}};
        PackageStatus status=append(parts,row,4);
        if (status!=PACKAGE_OK) return status;
    }
    return PACKAGE_OK;
}

static PackageStatus fetch_rows(DictionaryPlan *plan,unsigned kind,Table *table,uint32_t limit) {
    PackageStatus status=dictionary_fetch(plan,limit);
    if (status!=PACKAGE_OK) return status;
    const DictionaryBatch *batch=dictionary_batch(plan);
    uint32_t fields=queries[kind].projection.count;
    for (uint32_t i=0;i<batch->count;i++) {
        status=collect(table,kind,batch->cells+i*fields);
        if (status!=PACKAGE_OK) return status;
    }
    return PACKAGE_OK;
}

static PackageStatus read_rows(DictionaryPlan *plan,unsigned kind,Table *table,uint32_t limit) {
    while (!plan->exhausted) {
        PackageStatus status=fetch_rows(plan,kind,table,limit);
        if (status!=PACKAGE_OK) return status;
    }
    if (table->count>1 && (kind==SOURCE || kind==ERRORS || kind==ARGUMENTS))
        qsort(table->rows,table->count,sizeof(*table->rows),coordinates);
    if (kind==SOURCE) {
        Table parts={0};
        PackageStatus status=assemble(table,&parts);
        clear(table);
        *table=parts;
        return status;
    }
    return PACKAGE_OK;
}

// Same field encoding as PortablePackageTest.text(ResultSet.getString(i)).
static void field(const DictionaryCell *cell) {
    if (cell->tag==DICTIONARY_NULL) {
        fputs(" 1 0",stdout);
        return;
    }
    char decimal[32];
    const char *text=cell->text;
    uint32_t length=cell->length;
    if (cell->tag==DICTIONARY_NUMBER) {
        length=(uint32_t)snprintf(decimal,sizeof(decimal),"%" PRId64,cell->number);
        text=decimal;
    }
    printf(" 0 %" PRIu32,length);
    if (length) putchar(' ');
    for (uint32_t i=0;i<length;i++) printf("%02x",(unsigned char)text[i]);
}

static void output(const Table *table,uint32_t fields) {
    printf("OK %zu %" PRIu32,table->count,fields);
    for (size_t i=0;i<table->count;i++)
        for (uint32_t j=0;j<fields;j++) field(&table->rows[i]->cell[j]);
    putchar('\n');
}

// R clears the channel error. Preserve the original E/F refusal.
static PackageStatus rejected(PackageLoopback *channel,DictionaryPlan *plan) {
    char code[PACKAGE_CODE_MAX+1];
    strcpy(code,channel->error);
    PackageStatus status=dictionary_release(plan);
    if (status!=PACKAGE_OK) {
        package_disconnect(channel);
        return status;
    }
    strcpy(channel->error,code);
    return PACKAGE_REJECTED;
}

static PackageStatus query(PackageLoopback *channel,unsigned kind,int all) {
    const Query *q=&queries[kind];
    const char *sql=all ? q->all : q->user;
    if (!sql) return PACKAGE_INPUT;
    DictionaryDescription projection=q->projection;
    if (all) strcpy(projection.columns[0].name,"OWNER");
    DictionaryPlan plan={0};
    Table table={0};
    PackageStatus status=dictionary_prepare(&plan,&channel->wire,sql,(uint32_t)strlen(sql),&projection);
    if (status==PACKAGE_OK) status=dictionary_execute(&plan);
    if (status==PACKAGE_OK) status=read_rows(&plan,kind,&table,dictionary_limit(&plan));
    if (status==PACKAGE_OK) status=dictionary_release(&plan);
    else if (status==PACKAGE_REJECTED && plan.id) status=rejected(channel,&plan);
    if (plan.id) package_disconnect(channel); // Never outlive the stack plan.
    if (status==PACKAGE_OK) output(&table,kind==SOURCE ? 4 : projection.count);
    clear(&table);
    return status;
}

// Keep the SELECT alive across commands. FETCH_SOURCE acknowledges exactly
// one F; only READ_SOURCE returns bytes, after validating the entire snapshot.
typedef struct {
    DictionaryPlan plan;
    Table pieces;
    int delivered;
} Source;

static PackageStatus source_command(PackageLoopback *channel,Source *source,const char *line) {
    static const char sql[]="select * from user_source where type='PACKAGE BODY' order by line";
    DictionaryPlan *plan=&source->plan;
    Table *pieces=&source->pieces;
    PackageStatus status=PACKAGE_OK;
    if (!strcmp(line,"OPEN_SOURCE")) {
        if (plan->cursor) return PACKAGE_INPUT;
        if (!plan->id)
            status=dictionary_prepare(plan,&channel->wire,sql,sizeof(sql)-1,&queries[SOURCE].projection);
        if (status==PACKAGE_OK) status=dictionary_execute(plan);
        if (status==PACKAGE_OK) {
            source->delivered=0;
            puts("OPEN_SOURCE OK");
        }
    } else if (!strcmp(line,"CLOSE_SOURCE") || !strcmp(line,"RELEASE_SOURCE")) {
        int release=!strcmp(line,"RELEASE_SOURCE");
        status=release ? dictionary_release(plan) : dictionary_close_cursor(plan);
        clear(pieces);
        if (status==PACKAGE_OK) printf("%s OK\n",line);
        else if (plan->cursor) package_disconnect(channel);
        return status;
    } else if (!plan->cursor || source->delivered) {
        return PACKAGE_INPUT;
    } else if (!strcmp(line,"FETCH_SOURCE")) {
        status=fetch_rows(plan,SOURCE,pieces,1);
        if (status==PACKAGE_OK) printf("FETCH_SOURCE OK %" PRIu32 "\n",dictionary_batch(plan)->count);
    } else if (!strcmp(line,"READ_SOURCE")) {
        status=read_rows(plan,SOURCE,pieces,1);
        if (status==PACKAGE_OK && pieces->count &&
            (pieces->count!=1 || !is(pieces->rows[0]->cell+2,"PACKAGE BODY")))
            status=PACKAGE_PROTOCOL;
        if (status==PACKAGE_OK) {
            output(pieces,4);
            source->delivered=1;
        }
        clear(pieces);
    } else return PACKAGE_INPUT;
    if (status==PACKAGE_REJECTED) {
        clear(pieces);
        if (plan->id) return rejected(channel,plan);
    }
    return status;
}

static PackageStatus command(PackageLoopback *channel,Source *source,const char *line) {
    int all=!strncmp(line,"SYS.ALL_",8);
    if (!all && strncmp(line,"USER_",5)) return source_command(channel,source,line);
    const char *name=line+(all ? 8 : 5);
    for (unsigned i=0;i<sizeof(queries)/sizeof(*queries);i++) {
        if (!strcmp(name,queries[i].name)) return query(channel,i,all);
    }
    return PACKAGE_INPUT;
}

static int commands(PackageLoopback *channel,Source *source) {
    char line[32];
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
        PackageStatus status=command(channel,source,line);
        if (status==PACKAGE_REJECTED) printf("REJECTED %s\n",channel->error);
        else if (status!=PACKAGE_OK) {
            puts(status==PACKAGE_PROTOCOL ? "PROTOCOL" :
                 status==PACKAGE_TRANSPORT ? "TRANSPORT" : "INPUT");
            return EXIT_FAILURE;
        }
        if (fflush(stdout) || ferror(stdout) || !channel->session) return EXIT_FAILURE;
    }
    return length || ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    struct stat output;
    if (argc!=2 || !*argv[1] || strspn(argv[1],"0123456789")!=strlen(argv[1]) ||
        fstat(STDOUT_FILENO,&output) || !S_ISFIFO(output.st_mode)) return EXIT_FAILURE;
    unsigned long port=strtoul(argv[1],NULL,10);
    if (!port || port>65535) return EXIT_FAILURE;
    PackageLoopback channel;
    PackageStatus status=package_connect(&channel,(uint16_t)port,5000);
    if (status!=PACKAGE_OK) {
        puts(status==PACKAGE_BAD_VERSION ? "H BAD_VERSION" : "H ERROR");
        return EXIT_FAILURE;
    }
    puts("H OK");
    Source source={0};
    int rc=fflush(stdout) ? EXIT_FAILURE : commands(&channel,&source);
    package_disconnect(&channel);
    clear(&source.pieces);
    return rc;
}
