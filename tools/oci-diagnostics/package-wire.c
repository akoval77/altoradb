#include "package-wire.h"
#include <string.h>

static uint16_t get16(const uint8_t *p) {
    return (uint16_t)(p[0] | (uint16_t)p[1]<<8);
}

static uint32_t get32(const uint8_t *p) {
    return get16(p) | (uint32_t)get16(p+2)<<16;
}

static uint64_t get64(const uint8_t *p) {
    return get32(p) | (uint64_t)get32(p+4)<<32;
}

static void wipe(void *data,size_t size) {
    volatile unsigned char *p=data;
    while (size--) *p++=0;
}

void package_forget(PackageHello *hello) {
    if (hello) wipe(hello,sizeof(*hello));
}

PackageStatus package_hello(const PackageWire *wire,PackageHello *hello) {
    package_forget(hello);
    if (!hello || !wire || !wire->exchange || !wire->close) return PACKAGE_INPUT;

    const uint8_t version=12;
    uint8_t reply[31]={0};
    uint32_t length=0;
    PackageStatus status=wire->exchange(wire->context,'H',&version,1,reply,sizeof(reply),&length);
    if (status==PACKAGE_OK) {
        if (length!=sizeof(reply) || reply[0]!=version || get32(reply+1)!=4095 ||
            !get64(reply+5) || !get16(reply+13)) {
            status=PACKAGE_PROTOCOL;
        } else {
            hello->session=get64(reply+5);
            hello->port=get16(reply+13);
            memcpy(hello->secret,reply+15,sizeof(hello->secret));
        }
    }
    wipe(reply,sizeof(reply));
    if (status!=PACKAGE_OK) wire->close(wire->context);
    return status;
}
