// The login Keychain's generic passwords, for `keychain.blood`: one secret per service and account.
// Windows has `keychain_win.c`; on any other system the calls answer "unimplemented" and are never made.
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifdef __APPLE__
#include <Security/Security.h>

static CFMutableDictionaryRef item(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
  CFMutableDictionaryRef q = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
  CFStringRef s = CFStringCreateWithBytes(NULL, service, (CFIndex)service_len, kCFStringEncodingUTF8, false);
  CFStringRef a = CFStringCreateWithBytes(NULL, account, (CFIndex)account_len, kCFStringEncodingUTF8, false);
  CFDictionarySetValue(q, kSecClass, kSecClassGenericPassword);
  if (s) { CFDictionarySetValue(q, kSecAttrService, s); CFRelease(s); }
  if (a) { CFDictionarySetValue(q, kSecAttrAccount, a); CFRelease(a); }
  return q;
}

// The secret's length, or the system's status (below zero).
int64_t zlo_keychain_get(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len, uint8_t *out, size_t cap) {
  CFMutableDictionaryRef q = item(service, service_len, account, account_len);
  CFDictionarySetValue(q, kSecReturnData, kCFBooleanTrue);
  CFTypeRef found = NULL;
  OSStatus s = SecItemCopyMatching(q, &found);
  CFRelease(q);
  if (s != errSecSuccess) return s < 0 ? s : -s;
  CFDataRef data = found;
  size_t n = (size_t)CFDataGetLength(data);
  int64_t r = n <= cap ? (int64_t)n : errSecBufferTooSmall;
  if (r >= 0) memcpy(out, CFDataGetBytePtr(data), n);
  CFRelease(found);
  return r;
}

// Adds the secret or puts it in the old one's place; 0, or the system's status.
int64_t zlo_keychain_set(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len, const uint8_t *secret, size_t secret_len) {
  CFMutableDictionaryRef q = item(service, service_len, account, account_len);
  CFDataRef data = CFDataCreate(NULL, secret, (CFIndex)secret_len);
  const void *key = kSecValueData, *value = data;
  CFDictionaryRef change = CFDictionaryCreate(NULL, &key, &value, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
  OSStatus s = SecItemUpdate(q, change);
  if (s == errSecItemNotFound) {
    CFDictionarySetValue(q, kSecValueData, data);
    s = SecItemAdd(q, NULL);
  }
  CFRelease(change);
  CFRelease(data);
  CFRelease(q);
  return s < 0 ? s : -s;
}

int64_t zlo_keychain_delete(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
  CFMutableDictionaryRef q = item(service, service_len, account, account_len);
  OSStatus s = SecItemDelete(q);
  CFRelease(q);
  return s < 0 ? s : -s;
}

// What the system says about a status, for a person.
int64_t zlo_keychain_words(int64_t status, uint8_t *out, size_t cap) {
  CFStringRef words = SecCopyErrorMessageString((OSStatus)status, NULL);
  if (!cap) return 0;
  if (!words || !CFStringGetCString(words, (char *)out, (CFIndex)cap, kCFStringEncodingUTF8)) snprintf((char *)out, cap, "error %lld", (long long)status);
  if (words) CFRelease(words);
  return (int64_t)strlen((char *)out);
}
#elif !defined(_WIN32)
enum { UNIMPLEMENTED = -4 };
int64_t zlo_keychain_get(const uint8_t *s, size_t sn, const uint8_t *a, size_t an, uint8_t *out, size_t cap) { (void)s; (void)sn; (void)a; (void)an; (void)out; (void)cap; return UNIMPLEMENTED; }
int64_t zlo_keychain_set(const uint8_t *s, size_t sn, const uint8_t *a, size_t an, const uint8_t *v, size_t vn) { (void)s; (void)sn; (void)a; (void)an; (void)v; (void)vn; return UNIMPLEMENTED; }
int64_t zlo_keychain_delete(const uint8_t *s, size_t sn, const uint8_t *a, size_t an) { (void)s; (void)sn; (void)a; (void)an; return UNIMPLEMENTED; }
int64_t zlo_keychain_words(int64_t status, uint8_t *out, size_t cap) { int n = snprintf((char *)out, cap, "error %lld", (long long)status); return n < 0 || (size_t)n >= cap ? 0 : n; }
#endif
