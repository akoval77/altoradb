// Synthetic stock calls over one v12 connection. stdout is a private pipe to
// the test parent. It carries values and must never be redirected to a log.
#include "package-loopback.h"
#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const char sql[]="begin altora.stock_search.first_available(:p1,:p2,:p3); end;";

typedef struct {
    BlockPlan plan;
    char status[16];
} Search;

typedef struct {
    PackageLoopback channel;
    // Keep stable addresses, including room for the server to reject plan 17.
    Search stack[17];
    size_t count;
} Client;

static int integer(const char *s,int64_t *value) {
    if (!*s || (*s!='-' && (*s<'0' || *s>'9'))) return 0;
    char *end;
    errno=0;
    intmax_t n=strtoimax(s,&end,10);
    if (errno || *end || n<INT64_MIN || n>INT64_MAX) return 0;
    *value=(int64_t)n;
    return 1;
}

static PackageStatus prepare(Client *client) {
    if (client->count==sizeof(client->stack)/sizeof(client->stack[0])) return PACKAGE_INPUT;
    PackageLoopback *c=&client->channel;
    BlockPlan *plan=&client->stack[client->count].plan;
    PackageStatus status=block_prepare(plan,&c->wire,c->session,sql,sizeof(sql)-1);
    if (status!=PACKAGE_OK) return status;
    const BlockDescription *d=block_describe(plan);
    if (!d || d->count!=3) return PACKAGE_PROTOCOL;
    const BlockSlot *s=d->slots;
    if (strcmp(s[0].name,"P1") || s[0].direction!=BLOCK_IN || s[0].width ||
        strcmp(s[1].name,"P2") || s[1].direction!=BLOCK_OUT || s[1].width ||
        strcmp(s[2].name,"P3") || s[2].direction!=BLOCK_OUT || s[2].width!=BLOCK_MAX_TEXT)
        return PACKAGE_PROTOCOL;
    ++client->count;
    printf("PREPARE OK %" PRIu32 "\n",s[2].width);
    return PACKAGE_OK;
}

static void print_text(const BlockValue *text) {
    printf(" %d %" PRIu32,text->tag==BLOCK_NULL,text->length);
    if (text->length) putchar(' ');
    for (uint32_t i=0;i<text->length;i++) printf("%02x",(unsigned char)text->text[i]);
    putchar('\n');
}

static PackageStatus search(PackageLoopback *c,Search *call,char *last) {
    int64_t capacity=sizeof(call->status);
    char *size=strchr(last,' ');
    if (size) {
        *size++=0;
        if (!integer(size,&capacity) || capacity<0 || capacity>(int64_t)sizeof(call->status))
            return PACKAGE_INPUT;
    }
    BlockBind binds[3]={0};
    if (strcmp(last,"NULL")) {
        binds[0].input.tag=BLOCK_NUMBER;
        if (!integer(last,&binds[0].input.number)) return PACKAGE_INPUT;
    }
    binds[1].capacity=8;
    binds[2].capacity=(uint32_t)capacity;
    binds[2].output=call->status;
    BlockPlan *plan=&call->plan;
    PackageStatus status=block_execute(plan,&c->wire,c->session,binds,3);
    if (status!=PACKAGE_OK) {
        if (block_output(plan,1) || block_output(plan,2)) return PACKAGE_PROTOCOL;
        return status;
    }
    const BlockValue *id=block_output(plan,1),*text=block_output(plan,2);
    if (!id || !text) return PACKAGE_PROTOCOL;
    // Both NULL flags are explicit. Lengths are in bytes before hex encoding.
    int missing=id->tag==BLOCK_NULL;
    printf("SEARCH OK %d %d %" PRId64,missing,missing ? 0 : 8,id->number);
    print_text(text);
    return PACKAGE_OK;
}

// Keep the temporary plan alive until R or disconnect, even on error.
// Copy the result before R. Only the text bytes live in our own buffer.
static PackageStatus output(PackageLoopback *c,const char *command,const char *label) {
    int get=!strcmp(label,"GET_LINE");
    BlockPlan plan={0};
    PackageStatus status=block_prepare(&plan,&c->wire,c->session,command,(uint32_t)strlen(command));
    if (status!=PACKAGE_OK) return status;
    const BlockDescription *d=block_describe(&plan);
    if (!d || d->count!=(get ? 2u : 0u) ||
        (get && (strcmp(d->slots[0].name,"S") || d->slots[0].direction!=BLOCK_OUT ||
                 d->slots[0].width!=BLOCK_MAX_TEXT || strcmp(d->slots[1].name,"N") ||
                 d->slots[1].direction!=BLOCK_OUT || d->slots[1].width))) {
        package_disconnect(c);
        return PACKAGE_PROTOCOL;
    }
    char bytes[BLOCK_MAX_TEXT];
    BlockBind binds[]={{.capacity=sizeof(bytes),.output=bytes},{.capacity=4}};
    status=block_execute(&plan,&c->wire,c->session,get ? binds : NULL,d->count);
    BlockValue line={0};
    int64_t code=0;
    if (status==PACKAGE_OK && get) {
        const BlockValue *text=block_output(&plan,0),*n=block_output(&plan,1);
        if (!text || !n || n->tag!=BLOCK_NUMBER || n->number!=(text->tag==BLOCK_NULL))
            status=PACKAGE_PROTOCOL;
        else {
            line=*text;
            code=n->number;
        }
    }
    if (status==PACKAGE_OK) status=block_release(&plan,&c->wire,c->session);
    if (status!=PACKAGE_OK) {
        package_disconnect(c);
        return status;
    }
    if (get) {
        printf("GET_LINE OK %" PRId64,code);
        print_text(&line);
    } else printf("%s OK\n",label);
    return PACKAGE_OK;
}

static PackageStatus command(Client *client,char *line) {
    PackageLoopback *c=&client->channel;
    if (!strcmp(line,"ENABLE")) return output(c,"begin dbms_output.enable(null); end;",line);
    if (!strcmp(line,"PUT_EMPTY")) return output(c,"begin dbms_output.put_line(null); end;",line);
    if (!strcmp(line,"GET_LINE")) return output(c,"begin dbms_output.get_line(:s,:n); end;",line);
    if (!strcmp(line,"ROLLBACK")) {
        PackageStatus status=package_rollback(c);
        if (status==PACKAGE_OK) puts("ROLLBACK OK");
        return status;
    }
    if (!strcmp(line,"PREPARE")) return prepare(client);
    if (!client->count) return PACKAGE_INPUT;
    Search *call=&client->stack[client->count-1];
    PackageStatus status;
    if (!strcmp(line,"RELEASE")) {
        status=block_release(&call->plan,&c->wire,c->session);
        if (status==PACKAGE_OK) puts("RELEASE OK");
    } else if (!strncmp(line,"SEARCH ",7)) {
        status=search(c,call,line+7);
    } else return PACKAGE_INPUT;
    if (!call->plan.id) --client->count;
    return status;
}

static int commands(Client *client) {
    char line[64];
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
        else if (status!=PACKAGE_OK) {
            puts(status==PACKAGE_PROTOCOL ? "PROTOCOL" :
                 status==PACKAGE_TRANSPORT ? "TRANSPORT" : "INPUT");
            return EXIT_FAILURE;
        }
        if (fflush(stdout) || ferror(stdout) || !client->channel.session) return EXIT_FAILURE;
    }
    return length || ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    int64_t port;
    if (argc!=2 || !integer(argv[1],&port) || port<1 || port>65535) return EXIT_FAILURE;
    Client client={0};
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
