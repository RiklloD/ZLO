// What the app asks of Windows itself beside its window: to open something, to be started at login, to know
// and to end a process, and to be the only one of its kind. Said in win.blood.
#include "win.h"
#include <shellapi.h>
#include <shlwapi.h>
#include <tlhelp32.h>
#include <userenv.h>
#include <process.h>
#include <stdio.h>

// --- opening ---

uint64_t zlo_win_show(const uint8_t *path, size_t path_len);

// "Open" would run a program or a script, and the files pressed on in ZLO were often made by an agent: such a one
// is shown in its folder, where the person sees what it is.
static bool runs(const wchar_t *path) {
  const wchar_t *end = PathFindExtensionW(path);
  return *end && AssocIsDangerous(end) && !PathIsDirectoryW(path);
}

uint64_t zlo_win_open(const uint8_t *what, size_t what_len) {
  // Only allow safe web/mail URI schemes as links; arbitrary schemes (file://,
  // ms-msdt:, etc.) or UNC paths would bypass the local executable check or
  // leak credentials.
  bool link = (what_len > 7 && _strnicmp((const char *)what, "http://", 7) == 0)
    || (what_len > 8 && _strnicmp((const char *)what, "https://", 8) == 0)
    || (what_len > 7 && _strnicmp((const char *)what, "mailto:", 7) == 0);
  if (!link) {
    if (what_len >= 2 && ((what[0] == '\\' && what[1] == '\\') || (what[0] == '/' && what[1] == '/'))) {
      return ERROR_INVALID_PARAMETER;
    }
    for (size_t i = 0; i < what_len; i++) {
      if (what[i] == '/' || what[i] == '\\') break;
      if (what[i] == ':' && i != 1) return ERROR_INVALID_PARAMETER;
    }
  }
  wchar_t *w = link ? zlo_wide(what, what_len) : zlo_wide_path(what, what_len);
  if (!w || !*w) { free(w); return ERROR_INVALID_PARAMETER; }
  if (!link && runs(w)) { free(w); return zlo_win_show(what, what_len); }
  HRESULT com = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
  SHELLEXECUTEINFOW e = {.cbSize = sizeof e, .fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC, .lpFile = w, .nShow = SW_SHOWNORMAL};
  DWORD why = ShellExecuteExW(&e) ? 0 : GetLastError();
  if (SUCCEEDED(com)) CoUninitialize();
  free(w);
  return why;
}

// The folder a file is in, with the file marked in it.
uint64_t zlo_win_show(const uint8_t *path, size_t path_len) {
  wchar_t *w = zlo_wide_path(path, path_len);
  if (!w || wcschr(w, L'"')) { free(w); return ERROR_INVALID_PARAMETER; }
  size_t n = wcslen(w) + 32;
  wchar_t *args = malloc(n * sizeof *args);
  uint64_t why = ERROR_OUTOFMEMORY;
  if (args) {
    swprintf(args, n, L"/select,\"%ls\"", w);
    SHELLEXECUTEINFOW e = {.cbSize = sizeof e, .fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC, .lpFile = L"explorer.exe", .lpParameters = args, .nShow = SW_SHOWNORMAL};
    why = ShellExecuteExW(&e) ? 0 : GetLastError();
  }
  free(args);
  free(w);
  return why;
}

// A command line in a window of its own that stays open after it, in the person's folder. `line` is for
// cmd.exe, which every Windows has.
uint64_t zlo_win_terminal(const uint8_t *line, size_t line_len, const uint8_t *dir, size_t dir_len) {
  wchar_t *w = zlo_wide(line, line_len), *at = zlo_wide_path(dir, dir_len);
  wchar_t shell[MAX_PATH];
  uint64_t why = ERROR_INVALID_PARAMETER;
  UINT got = GetSystemDirectoryW(shell, MAX_PATH - 16);
  if (w && got && got < MAX_PATH - 16) {
    wcscat(shell, L"\\cmd.exe");
    size_t n = wcslen(w) + wcslen(shell) + 32;
    wchar_t *all = malloc(n * sizeof *all);
    if (all) {
      swprintf(all, n, *w ? L"\"%ls\" /d /s /k \"%ls\"" : L"\"%ls\" /d", shell, w);
      STARTUPINFOW si = {.cb = sizeof si};
      PROCESS_INFORMATION pi;
      // With the variables a terminal opened now would have: an installer may have added to PATH since ZLO started.
      void *env = NULL;
      HANDLE me = NULL;
      if (OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &me)) {
        if (!CreateEnvironmentBlock(&env, me, FALSE)) env = NULL;
        CloseHandle(me);
      }
      if (CreateProcessW(shell, all, NULL, NULL, FALSE, CREATE_NEW_CONSOLE | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT, env, at && *at ? at : NULL, &si, &pi)) {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        why = 0;
      } else why = GetLastError();
      if (env) DestroyEnvironmentBlock(env);
    }
    free(all);
  }
  free(w);
  free(at);
  return why;
}

// PATH as the system would give it to a program started now, which this process may have an older one of.
int64_t zlo_win_path(uint8_t *out, size_t cap) {
  HANDLE me;
  void *env = NULL;
  int64_t n = 0;
  if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &me)) return 0;
  if (CreateEnvironmentBlock(&env, me, FALSE)) {
    for (const wchar_t *v = env; *v; v += wcslen(v) + 1) if (_wcsnicmp(v, L"PATH=", 5) == 0) { n = zlo_narrow(v + 5, out, cap); break; }
    DestroyEnvironmentBlock(env);
  }
  CloseHandle(me);
  return n < 0 ? 0 : n;
}

// The time zone as the rest of the world calls it (Europe/Paris): Windows has names of its own, and ICU, a part of
// Windows since 2019, knows which is which.
int64_t zlo_win_zone(uint8_t *out, size_t cap) {
  typedef int32_t (__cdecl *Default)(wchar_t *result, int32_t cap, int *status);
  HMODULE icu = LoadLibraryExW(L"icu.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
  if (!icu) return 0;
  Default ask = (Default)(void *)GetProcAddress(icu, "ucal_getDefaultTimeZone");
  wchar_t name[128];
  int status = 0;
  int64_t n = 0;
  if (ask) {
    int32_t len = ask(name, 127, &status);
    if (status <= 0 && len > 0 && len < 128) { name[len] = 0; n = zlo_narrow(name, out, cap); }
  }
  FreeLibrary(icu);
  return n < 0 ? 0 : n;
}

// --- login ---

#define RUN L"Software\\Microsoft\\Windows\\CurrentVersion\\Run"
// Where Task Manager and Settings keep that the person turned an entry off: an odd first byte.
#define APPROVED L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run"

int64_t zlo_win_login_read(const uint8_t *name, size_t name_len, uint8_t *out, size_t cap) {
  wchar_t *w = zlo_wide(name, name_len);
  wchar_t said[2048];
  DWORD size = sizeof said - sizeof *said;
  int64_t n = 0;
  if (w && RegGetValueW(HKEY_CURRENT_USER, RUN, w, RRF_RT_REG_SZ, NULL, said, &size) == ERROR_SUCCESS) {
    BYTE state[16] = {0};
    DWORD len = sizeof state;
    bool off = RegGetValueW(HKEY_CURRENT_USER, APPROVED, w, RRF_RT_REG_BINARY, NULL, state, &len) == ERROR_SUCCESS && len && (state[0] & 1);
    n = off ? 0 : zlo_narrow(said, out, cap);
  }
  free(w);
  return n;
}

uint64_t zlo_win_login_write(const uint8_t *name, size_t name_len, const uint8_t *command, size_t command_len) {
  wchar_t *w = zlo_wide(name, name_len), *c = zlo_wide(command, command_len);
  LSTATUS s = ERROR_INVALID_PARAMETER;
  if (w && c) {
    // An entry that was turned off elsewhere is on again, or it would stay off without a word.
    RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, w);
    if (*c) s = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w, REG_SZ, c, (DWORD)((wcslen(c) + 1) * sizeof *c));
    else {
      s = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w);
      if (s == ERROR_FILE_NOT_FOUND) s = ERROR_SUCCESS;
    }
  }
  free(w);
  free(c);
  return (uint64_t)s;
}

// --- processes ---

int64_t zlo_win_program(uint32_t pid, uint8_t *out, size_t cap) {
  HANDLE p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
  if (!p) return 0;
  int64_t n = 0;
  wchar_t path[4096];
  DWORD len = 4096;
  // One that ended is still known for as long as somebody holds its handle.
  if (WaitForSingleObject(p, 0) == WAIT_TIMEOUT && QueryFullProcessImageNameW(p, 0, path, &len)) n = zlo_narrow(path, out, cap);
  CloseHandle(p);
  return n < 0 ? 0 : n;
}

static uint64_t born(DWORD pid) {
  FILETIME made, a, b, c;
  HANDLE p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
  if (!p) return 0;
  bool ok = GetProcessTimes(p, &made, &a, &b, &c);
  CloseHandle(p);
  return ok ? ((uint64_t)made.dwHighDateTime << 32) | made.dwLowDateTime : 0;
}

// Windows leaves the number of a parent that is gone, and gives it to somebody else in time: such a one is
// younger than its child, and no parent.
uint32_t zlo_win_parent(uint32_t pid) {
  HANDLE all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
  if (all == INVALID_HANDLE_VALUE) return 0;
  PROCESSENTRY32W e = {.dwSize = sizeof e};
  uint32_t parent = 0;
  for (BOOL on = Process32FirstW(all, &e); on; on = Process32NextW(all, &e)) if (e.th32ProcessID == pid) { parent = e.th32ParentProcessID; break; }
  CloseHandle(all);
  if (!parent) return 0;
  uint64_t its = born(parent), mine = born(pid);
  return its && mine && its <= mine ? parent : 0;
}

static void stop_name(uint32_t pid, wchar_t out[40]) { swprintf(out, 40, L"Local\\zlo-stop-%lu", (unsigned long)pid); }

// Asks a ZLO, the app or its engine, to end by itself: 0 where it does not listen for that.
uint64_t zlo_win_stop(uint32_t pid) {
  wchar_t name[40];
  stop_name(pid, name);
  HANDLE e = OpenEventW(EVENT_MODIFY_STATE, FALSE, name);
  if (!e) return 0;
  BOOL told = SetEvent(e);
  CloseHandle(e);
  return told ? 1 : 0;
}

// Ends it, whatever it is doing.
uint64_t zlo_win_kill(uint32_t pid) {
  HANDLE p = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
  if (!p) return 0;
  BOOL done = TerminateProcess(p, 1);
  CloseHandle(p);
  return done ? 1 : 0;
}

static HANDLE stop_asked;

// The person signs out, or an installer wants this program closed. Windows ends a process once all its windows have
// answered, so this one, which nobody sees, holds its answer back while the app closes by itself.
static LRESULT CALLBACK last_words(HWND w, UINT m, WPARAM a, LPARAM b) {
  if (m == WM_ENDSESSION && a) { SetEvent(stop_asked); Sleep(8000); return 0; }
  return DefWindowProcW(w, m, a, b);
}

static unsigned __stdcall session(void *none) {
  (void)none;
  WNDCLASSW c = {.lpfnWndProc = last_words, .hInstance = GetModuleHandleW(NULL), .lpszClassName = L"ZLO.Session"};
  if (!RegisterClassW(&c) || !CreateWindowExW(WS_EX_TOOLWINDOW, c.lpszClassName, L"", WS_POPUP, 0, 0, 0, 0, NULL, NULL, c.hInstance, NULL)) return 0;
  MSG m;
  while (GetMessageW(&m, NULL, 0, 0) > 0) DispatchMessageW(&m);
  return 0;
}

// Signalled once somebody asked this process to end: Windows, an update, the one who takes ZLO off, a script.
int32_t zlo_win_stop_door(void) {
  wchar_t name[40];
  stop_name(GetCurrentProcessId(), name);
  stop_asked = CreateEventW(NULL, TRUE, FALSE, name);
  if (stop_asked) {
    HANDLE t = (HANDLE)_beginthreadex(NULL, 0, session, NULL, 0, NULL);
    if (t) CloseHandle(t);
  }
  return (int32_t)(intptr_t)stop_asked;
}

// --- one of its kind ---

static HANDLE heard;

static HANDLE event_of(const wchar_t *name, const wchar_t *what) {
  wchar_t all[160];
  if (swprintf(all, 160, L"Local\\zlo-%ls-%ls", what, name) < 0) return NULL;
  return CreateEventW(NULL, TRUE, FALSE, all);
}

int32_t zlo_win_single(const uint8_t *name, size_t name_len) {
  wchar_t *w = zlo_wide(name, name_len);
  if (!w || !*w || wcslen(w) > 80 || wcschr(w, L'\\')) { free(w); return -1; }
  SetLastError(0);
  HANDLE door = event_of(w, L"knock");
  bool open = door && GetLastError() == ERROR_ALREADY_EXISTS;
  HANDLE answer = door ? event_of(w, L"heard") : NULL;
  free(w);
  if (!door || !answer) {
    if (door) CloseHandle(door);
    return -1;
  }
  if (!open) { heard = answer; return (int32_t)(intptr_t)door; }
  // The one that is open comes forward: this launch has the leave to, as the person just started it.
  AllowSetForegroundWindow(ASFW_ANY);
  ResetEvent(answer);
  SetEvent(door);
  bool taken = WaitForSingleObject(answer, 5000) == WAIT_OBJECT_0;
  CloseHandle(answer);
  CloseHandle(door);
  return taken ? 0 : -1;
}

void zlo_win_knocked(int32_t door) {
  ResetEvent((HANDLE)(intptr_t)door);
  if (heard) SetEvent(heard);
}

// --- the program's own file, replaced by an update ---

// The same file keeps its number when it is renamed, which is what an update does to a program that runs.
static bool number_of(const wchar_t *path, uint64_t out[2]) {
  HANDLE f = CreateFileW(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL, OPEN_EXISTING, 0, NULL);
  if (f == INVALID_HANDLE_VALUE) return false;
  BY_HANDLE_FILE_INFORMATION is;
  bool ok = GetFileInformationByHandle(f, &is);
  CloseHandle(f);
  if (ok) { out[0] = is.dwVolumeSerialNumber; out[1] = (uint64_t)is.nFileIndexHigh << 32 | is.nFileIndexLow; }
  return ok;
}

// Whether another file is at `path` by now than when this was first asked, which the window does as it starts.
uint64_t zlo_win_replaced(const uint8_t *path, size_t path_len) {
  static uint64_t first[2];
  static LONG known;
  wchar_t *w = zlo_wide_path(path, path_len);
  uint64_t now[2];
  bool there = w && number_of(w, now);
  free(w);
  if (!there) return 0;
  if (InterlockedCompareExchange(&known, 1, 0) == 0) { memcpy(first, now, sizeof first); return 0; }
  return memcmp(first, now, sizeof first) != 0;
}

// Starts the program at `path`, told to wait for the end of this process first (`--after`). It inherits this one's
// environment, for a window on other data opens on that again, and none of its handles.
uint64_t zlo_win_reopen(const uint8_t *path, size_t path_len) {
  wchar_t *w = zlo_wide_path(path, path_len);
  if (!w || wcschr(w, L'"')) { free(w); return ERROR_INVALID_PARAMETER; }
  size_t n = wcslen(w) + 40;
  wchar_t *line = malloc(n * sizeof *line);
  uint64_t why = ERROR_OUTOFMEMORY;
  if (line) {
    swprintf(line, n, L"\"%ls\" --after %lu", w, (unsigned long)GetCurrentProcessId());
    STARTUPINFOW si = {.cb = sizeof si};
    PROCESS_INFORMATION pi;
    // Out of a job that would end it with this process, where the job lets it.
    BOOL ok = CreateProcessW(w, line, NULL, NULL, FALSE, CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP, NULL, NULL, &si, &pi) ||
              CreateProcessW(w, line, NULL, NULL, FALSE, CREATE_NEW_PROCESS_GROUP, NULL, NULL, &si, &pi);
    why = ok ? 0 : GetLastError();
    // The new window may come to the front, as this one was.
    if (ok) { AllowSetForegroundWindow(pi.dwProcessId); CloseHandle(pi.hThread); CloseHandle(pi.hProcess); }
  }
  free(line);
  free(w);
  return why;
}

// Waits until process `pid` has ended, a minute at most.
void zlo_win_after(uint32_t pid) {
  HANDLE p = pid ? OpenProcess(SYNCHRONIZE, FALSE, pid) : NULL;
  if (!p) return;
  WaitForSingleObject(p, 60000);
  CloseHandle(p);
}
