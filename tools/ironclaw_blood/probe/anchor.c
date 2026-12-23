// For the command-line probe alone, never the app: `dev/tls-check` names its throwaway authority in
// SSL_CERT_FILE, as OpenSSL understands it by itself. macOS does not, and its trust store is the
// person's, so the probe trusts that one certificate besides the system's by answering the weak
// function of the same name in `tls/tls_shim.c`.
#include <Security/Security.h>
#include <stdio.h>
#include <stdlib.h>

CFArrayRef zlo_tls_test_anchors(void) {
  const char *path = getenv("SSL_CERT_FILE");
  FILE *f = path ? fopen(path, "rb") : NULL;
  if (!f) return NULL;
  UInt8 text[65536];
  size_t n = fread(text, 1, sizeof text, f);
  fclose(f);
  CFDataRef data = CFDataCreate(NULL, text, (CFIndex)n);
  CFArrayRef found = NULL;
  if (data) {
    SecExternalFormat format = kSecFormatPEMSequence;
    SecExternalItemType type = kSecItemTypeCertificate;
    if (SecItemImport(data, NULL, &format, &type, 0, NULL, NULL, &found) != errSecSuccess) found = NULL;
    CFRelease(data);
  }
  return found;
}
