#ifndef ALTORA_PACKAGE_WIRE_H
#define ALTORA_PACKAGE_WIRE_H

#include <stdint.h>

typedef enum {
    PACKAGE_OK,
    PACKAGE_INPUT,
    PACKAGE_BAD_VERSION,
    PACKAGE_REJECTED,
    PACKAGE_TRANSPORT,
    PACKAGE_PROTOCOL
} PackageStatus;

typedef struct {
    void *context;
    // One synchronous exchange. The transport owns framing, request IDs (none
    // for H) and the outer status. Return only the payload on success. Never
    // truncate to capacity. Map BAD_VERSION explicitly and retain other server
    // codes in context on PACKAGE_REJECTED. Do not retain the buffer pointers.
    PackageStatus (*exchange)(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length);
    // Invalidate the channel without another request. Safe if already closed.
    void (*close)(void *context);
} PackageWire;

typedef struct {
    uint64_t session;
    uint16_t port;
    uint8_t secret[16];
} PackageHello;

// Negotiate v12 once on a fresh channel. Failed exchanges close the channel.
// Never log the returned control data. Call package_forget when done with it.
PackageStatus package_hello(const PackageWire *wire,PackageHello *hello);
void package_forget(PackageHello *hello);

#endif
