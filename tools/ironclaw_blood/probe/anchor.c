// For the command-line probe alone, never the app: `dev/tls-check` names its throwaway authority in
// SSL_CERT_FILE, as OpenSSL understands it by itself. macOS and Windows do not, and their trust store is
// the person's, so the probe trusts that one certificate besides the system's by answering the weak
// function of the same name in `tls/tls_shim.c` and `tls/tls_win.h`.
#include <stdio.h>
#include <stdlib.h>
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wincrypt.h>

// The caller closes the store.
HCERTSTORE zlo_tls_test_anchors(void) {
  wchar_t path[1024];
  DWORD n = GetEnvironmentVariableW(L"SSL_CERT_FILE", path, 1024);
  HANDLE f = n && n < 1024 ? CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL) : INVALID_HANDLE_VALUE;
  if (f == INVALID_HANDLE_VALUE) return NULL;
  static char text[65536];
  DWORD got = 0;
  BOOL read = ReadFile(f, text, sizeof text, &got, NULL);
  CloseHandle(f);
  BYTE der[16384];
  DWORD size = sizeof der;
  if (!read || !CryptStringToBinaryA(text, got, CRYPT_STRING_BASE64HEADER, der, &size, NULL, NULL)) return NULL;
  HCERTSTORE store = CertOpenStore(CERT_STORE_PROV_MEMORY, 0, 0, 0, NULL);
  if (store) CertAddEncodedCertificateToStore(store, X509_ASN_ENCODING, der, size, CERT_STORE_ADD_ALWAYS, NULL);
  return store;
}
#else
#include <Security/Security.h>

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
#endif
