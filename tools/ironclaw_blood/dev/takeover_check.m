// For `dev/takeover-check`: the app's own calls for tokens and folders (`client/keychain_mac.c`, `host/folders_mac.m`) in a
// program without a window. VERSION only makes two builds of it differ, as two versions of ZLO do.
#import <Foundation/Foundation.h>
#import <Security/Security.h>
#include "mac.h"

int64_t zlo_keychain_get(const uint8_t *, size_t, const uint8_t *, size_t, uint8_t *, size_t);
int64_t zlo_keychain_set(const uint8_t *, size_t, const uint8_t *, size_t, const uint8_t *, size_t);
void *blood_mac_nswindow(uint64_t host) { return (void *)(host * 0); }
bool zlo_mac_seen(void) { return false; }
void zlo_mac_tell(NSString *what, NSString *rest) { (void)what; (void)rest; }
NSString *zlo_mac_text(const uint8_t *bytes, size_t len) { return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding]; }
int64_t zlo_mac_give(NSString *text, uint8_t *out, size_t cap) {
  size_t n = strlen(text.UTF8String ?: "");
  return n > cap ? 0 : (memcpy(out, text.UTF8String ?: "", n), (int64_t)n);
}

#define BYTES(s) (const uint8_t *)(s), strlen(s)
int main(int argc, char **argv) {
  @autoreleasepool {
    static uint8_t out[65536];
    // Instead of asking the person, macOS refuses.
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (argc < 3 || SecKeychainSetUserInteractionAllowed(false) != errSecSuccess) return 2;
    int64_t n = !strcmp(argv[1], "get")    ? zlo_keychain_get(BYTES("ZLO"), BYTES(argv[2]), out, sizeof out)
                : !strcmp(argv[1], "set")  ? zlo_keychain_set(BYTES("ZLO"), BYTES(argv[2]), BYTES(argv[3]))
                : !strcmp(argv[1], "keep") ? zlo_mac_folder_keep(BYTES(argv[2]), out, sizeof out)
                                           : zlo_mac_folder_open(BYTES(argv[2]), out, sizeof out);
    if (n < 0) return printf("refused %lld\n", (long long)n), 1;
    fwrite(out, 1, (size_t)n, stdout);
    return VERSION * 0;
  }
}
