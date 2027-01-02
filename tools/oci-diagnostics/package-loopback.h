#ifndef ALTORA_PACKAGE_LOOPBACK_H
#define ALTORA_PACKAGE_LOOPBACK_H

#include "block-wire.h"
#include "dictionary-wire.h"

// Keep at a stable address, serialize operations and release statements before
// disconnecting. No automatic reconnect. The timeout covers connect plus H,
// then each entire G, P, E, F, X, R or T exchange separately.
typedef struct {
    PackageWire wire;
    BlockSession blocks;
    uint64_t session,last;
    int fd,timeout_ms;
    int64_t deadline;
    char error[PACKAGE_CODE_MAX+1];
} PackageLoopback;

PackageStatus package_connect(PackageLoopback *channel,uint16_t port,int timeout_ms);
// A single T on the established session. Refusal leaves error in channel.
PackageStatus package_rollback(PackageLoopback *channel);
void package_disconnect(PackageLoopback *channel);

#endif
