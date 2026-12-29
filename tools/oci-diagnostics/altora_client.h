#ifndef ALTORA_CLIENT_H
#define ALTORA_CLIENT_H
#include <stdint.h>
typedef struct AltoraClient AltoraClient;
typedef struct {
    uint32_t ncols, nparams;
    char columns[32][31], params[32][31];
} AltoraMeta;
// Nonzero port only for an explicit valid decimal ALTORA_OCI_TEST_PORT.
uint16_t altora_port(void);
// Return NULL on success or a static error identifier. Only prepare creates a client.
const char *altora_prepare(AltoraClient **out,uint16_t port,const unsigned char *sql,uint32_t bytes,AltoraMeta *meta);
const char *altora_execute(AltoraClient *client,const int64_t *values,uint32_t count);
const char *altora_fetch(AltoraClient *client,uint32_t limit,int64_t *rows,uint32_t *received);
void altora_close(AltoraClient *client);
#endif
