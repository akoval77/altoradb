#include "package-api-internal.h"
#include "package-loopback.h"
#include <stdlib.h>

static void dispose_channel(void *context) {
    package_disconnect(context);
    free(context);
}

PackageStatus package_session_open(PackageSession **out,uint16_t port,int timeout_ms,
                                   PackageProfile profile) {
    if (!out || *out || !package_profile_valid(profile)) return PACKAGE_INPUT;
    PackageLoopback *channel=malloc(sizeof(*channel));
    if (!channel) return PACKAGE_INPUT;
    PackageStatus status=package_connect(channel,port,timeout_ms);
    if (status==PACKAGE_OK)
        status=package_session_adopt(out,&channel->wire,profile,dispose_channel);
    if (status!=PACKAGE_OK) dispose_channel(channel);
    return status;
}
