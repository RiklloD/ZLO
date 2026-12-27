// Windows' Credential Manager, for `keychain.blood`: one generic credential per service and account, encrypted by
// Windows for the person who is signed in. It is called `<service>/<account>` in the list Windows shows of them.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wincred.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// `errSecItemNotFound`, which `keychain.blood` knows.
#define NOT_FOUND (-25300)

static int64_t status(DWORD code) { return code == ERROR_NOT_FOUND ? NOT_FOUND : -(int64_t)(code ? code : ERROR_GEN_FAILURE); }

static wchar_t *joined(const uint8_t *a, size_t an, const uint8_t *b, size_t bn) {
  if (an + bn > 16000 || (an && memchr(a, 0, an)) || (bn && memchr(b, 0, bn))) return NULL;
  char *s = malloc(an + bn + 2);
  wchar_t *w = malloc((an + bn + 2) * sizeof *w);
  if (s && w) {
    memcpy(s, a, an);
    s[an] = '/';
    memcpy(s + an + 1, b, bn);
    s[an + 1 + bn] = 0;
    if (!MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, s, -1, w, (int)(an + bn + 2))) { free(w); w = NULL; }
  } else { free(w); w = NULL; }
  free(s);
  return w;
}

int64_t zlo_keychain_get(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len, uint8_t *out, size_t cap) {
  wchar_t *name = joined(service, service_len, account, account_len);
  if (!name) return status(ERROR_INVALID_PARAMETER);
  CREDENTIALW *c = NULL;
  int64_t r = CredReadW(name, CRED_TYPE_GENERIC, 0, &c) ? 0 : status(GetLastError());
  free(name);
  if (r < 0) return r;
  if (c->CredentialBlobSize > cap) r = status(ERROR_INSUFFICIENT_BUFFER);
  else { memcpy(out, c->CredentialBlob, c->CredentialBlobSize); r = c->CredentialBlobSize; }
  SecureZeroMemory(c->CredentialBlob, c->CredentialBlobSize);
  CredFree(c);
  return r;
}

int64_t zlo_keychain_set(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len, const uint8_t *secret, size_t secret_len) {
  wchar_t *name = joined(service, service_len, account, account_len);
  if (!name || secret_len > CRED_MAX_CREDENTIAL_BLOB_SIZE) { free(name); return status(name ? ERROR_INVALID_DATA : ERROR_INVALID_PARAMETER); }
  // On this computer alone, as the other systems keep it: it is this computer that was paired.
  CREDENTIALW c = {.Type = CRED_TYPE_GENERIC, .TargetName = name, .CredentialBlobSize = (DWORD)secret_len, .CredentialBlob = (BYTE *)secret, .Persist = CRED_PERSIST_LOCAL_MACHINE, .UserName = (LPWSTR)L"ZLO"};
  int64_t r = CredWriteW(&c, 0) ? 0 : status(GetLastError());
  free(name);
  return r;
}

int64_t zlo_keychain_delete(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
  wchar_t *name = joined(service, service_len, account, account_len);
  if (!name) return status(ERROR_INVALID_PARAMETER);
  int64_t r = CredDeleteW(name, CRED_TYPE_GENERIC, 0) ? 0 : status(GetLastError());
  free(name);
  return r;
}

int64_t zlo_keychain_words(int64_t code, uint8_t *out, size_t cap) {
  wchar_t w[256];
  DWORD n = FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, NULL, (DWORD)-code, 0, w, 256, NULL);
  while (n && (w[n - 1] == L'\n' || w[n - 1] == L'\r' || w[n - 1] == L' ' || w[n - 1] == L'.')) n--;
  int k = n ? WideCharToMultiByte(CP_UTF8, 0, w, (int)n, (char *)out, (int)cap, NULL, NULL) : 0;
  if (k > 0) return k;
  k = snprintf((char *)out, cap, "error %lld", (long long)-code);
  return k < 0 || (size_t)k >= cap ? 0 : k;
}
