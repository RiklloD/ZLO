// Who listens on this computer's TCP ports, for the dev servers the garden's desk offers: `lsof` says that elsewhere.
#include "win.h"
#include <winsock2.h>
#include <ws2tcpip.h>
#include <iphlpapi.h>
#include <tcpmib.h>
#include <winternl.h>
#include <stdio.h>

// The folder a process works in. Windows has no call for it; it stands in the process's own memory, at a place
// that is the same in every 64-bit Windows. Empty for one this person may not read.
static int64_t folder_of(HANDLE p, uint8_t *out, size_t cap) {
  PROCESS_BASIC_INFORMATION info;
  uint8_t *params = NULL;
  struct { USHORT len, max; uint32_t pad; const wchar_t *text; } dir;
  SIZE_T got;
  if (NtQueryInformationProcess(p, ProcessBasicInformation, &info, sizeof info, NULL) < 0 || !info.PebBaseAddress) return 0;
  if (!ReadProcessMemory(p, (uint8_t *)info.PebBaseAddress + 0x20, &params, sizeof params, &got) || !params) return 0;
  if (!ReadProcessMemory(p, params + 0x38, &dir, sizeof dir, &got) || !dir.text || !dir.len || dir.len > 8190) return 0;
  wchar_t path[4096];
  if (!ReadProcessMemory(p, dir.text, path, dir.len, &got)) return 0;
  path[dir.len / 2] = 0;
  return zlo_narrow(path, out, cap);
}

// One line for each: the port, the program's file and the folder it works in, with tabs between.
static size_t line_of(uint32_t port, DWORD pid, uint8_t *out, size_t cap) {
  HANDLE p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, FALSE, pid);
  if (!p) return 0;
  wchar_t path[4096];
  DWORD len = 4096;
  char name[1024], dir[8192];
  int64_t n = 0, d = 0;
  if (QueryFullProcessImageNameW(p, 0, path, &len)) {
    const wchar_t *file = wcsrchr(path, L'\\');
    n = zlo_narrow(file ? file + 1 : path, (uint8_t *)name, sizeof name);
    d = folder_of(p, (uint8_t *)dir, sizeof dir);
  }
  CloseHandle(p);
  if (n <= 0 || d <= 0) return 0;
  int k = snprintf((char *)out, cap, "%u\t%.*s\t%.*s\n", port, (int)n, name, (int)d, dir);
  return k > 0 && (size_t)k < cap ? (size_t)k : 0;
}

int64_t zlo_win_listening(uint8_t *out, size_t cap) {
  size_t used = 0;
  ULONG families[2] = {AF_INET, AF_INET6};
  for (int f = 0; f < 2; f++) {
    DWORD size = 0;
    void *all = NULL;
    DWORD why = GetExtendedTcpTable(NULL, &size, FALSE, families[f], TCP_TABLE_OWNER_PID_LISTENER, 0);
    for (int tries = 0; why == ERROR_INSUFFICIENT_BUFFER && tries < 4; tries++) {
      free(all);
      all = malloc(size);
      why = all ? GetExtendedTcpTable(all, &size, FALSE, families[f], TCP_TABLE_OWNER_PID_LISTENER, 0) : ERROR_OUTOFMEMORY;
    }
    if (why == 0 && all) {
      DWORD n = *(DWORD *)all;
      for (DWORD i = 0; i < n; i++) {
        DWORD port = f == 0 ? ((MIB_TCPTABLE_OWNER_PID *)all)->table[i].dwLocalPort : ((MIB_TCP6TABLE_OWNER_PID *)all)->table[i].dwLocalPort;
        DWORD pid = f == 0 ? ((MIB_TCPTABLE_OWNER_PID *)all)->table[i].dwOwningPid : ((MIB_TCP6TABLE_OWNER_PID *)all)->table[i].dwOwningPid;
        used += line_of(((port & 0xff) << 8) | ((port >> 8) & 0xff), pid, out + used, cap - used);
      }
    }
    free(all);
  }
  return (int64_t)used;
}
