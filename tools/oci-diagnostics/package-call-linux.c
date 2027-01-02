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

static PackageStatus search(PackageLoopback *c,Search *call,const char *last) {
    BlockBind binds[3]={0};
    if (strcmp(last,"NULL")) {
        binds[0].input.tag=BLOCK_NUMBER;
        if (!integer(last,&binds[0].input.number)) return PACKAGE_INPUT;
    }
    binds[1].capacity=8;
    binds[2].capacity=sizeof(call->status);
    binds[2].output=call->status;
    BlockPlan *plan=&call->plan;
    PackageStatus status=block_execute(plan,&c->wire,c->session,binds,3);
    if (status!=PACKAGE_OK) return status;
    const BlockValue *id=block_output(plan,1),*text=block_output(plan,2);
    if (!id || !text) return PACKAGE_PROTOCOL;
    // Both NULL flags are explicit. Lengths are in bytes before hex encoding.
    int missing=id->tag==BLOCK_NULL;
    printf("SEARCH OK %d %d %" PRId64 " %d %" PRIu32,missing,missing ? 0 : 8,
           id->number,text->tag==BLOCK_NULL,text->length);
    if (text->length) putchar(' ');
    for (uint32_t i=0;i<text->length;i++) printf("%02x",(unsigned char)text->text[i]);
    putchar('\n');
    return PACKAGE_OK;
}

static PackageStatus command(Client *client,const char *line) {
    if (!strcmp(line,"PREPARE")) return prepare(client);
    if (!client->count) return PACKAGE_INPUT;
    Search *call=&client->stack[client->count-1];
    PackageLoopback *c=&client->channel;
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
        if (fflush(stdout) || ferror(stdout)) return EXIT_FAILURE;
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
