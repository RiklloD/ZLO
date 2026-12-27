// What the person hands over on Windows: files and folders chosen in the system's own dialog, and files and
// pictures from the clipboard, which Blood's window knows only text of.
#include "win.h"
#include <shellapi.h>
#include <shlobj.h>
#include <shobjidl.h>
#include <wincodec.h>
#include <stdio.h>

void *blood_win_window(uint64_t host);

// --- the dialog ---

enum { ASK_FOLDER = 1, ASK_FILES = 3 };
enum { SAID = 65536 };

// One at a time, on a thread of its own: it has a message loop and stands until the person answers it.
typedef struct {
  HWND owner;
  wchar_t *title, *at, *named, *kinds;
  uint32_t what;
} Ask;

static SRWLOCK lock = SRWLOCK_INIT;
static enum { NONE, OPEN, DONE, FAILED_TO } state;
static bool stop;
static IFileOpenDialog *shown;
static uint8_t said[SAID];
static size_t said_len;

static void answer(IShellItem *item) {
  wchar_t *path = NULL;
  if (FAILED(IShellItem_GetDisplayName(item, SIGDN_FILESYSPATH, &path))) return;
  // Every path of ZLO's has `/` between its folders.
  for (wchar_t *c = path; *c; c++) if (*c == L'\\') *c = L'/';
  AcquireSRWLockExclusive(&lock);
  int64_t n = said_len + 1 < SAID ? zlo_narrow(path, said + said_len, SAID - said_len - 1) : -1;
  if (n > 0) { said_len += (size_t)n; said[said_len++] = '\n'; }
  ReleaseSRWLockExclusive(&lock);
  CoTaskMemFree(path);
}

static HRESULT ask(const Ask *a) {
  IFileOpenDialog *d = NULL;
  HRESULT hr = CoCreateInstance(&CLSID_FileOpenDialog, NULL, CLSCTX_INPROC_SERVER, &IID_IFileOpenDialog, (void **)&d);
  if (FAILED(hr)) return hr;
  FILEOPENDIALOGOPTIONS o = 0;
  IFileOpenDialog_GetOptions(d, &o);
  o |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
  o |= a->what == ASK_FOLDER ? FOS_PICKFOLDERS : FOS_FILEMUSTEXIST;
  if (a->what == ASK_FILES) o |= FOS_ALLOWMULTISELECT;
  IFileOpenDialog_SetOptions(d, o);
  if (a->title && *a->title) IFileOpenDialog_SetTitle(d, a->title);
  IShellItem *from = NULL;
  if (a->at && *a->at && SUCCEEDED(SHCreateItemFromParsingName(a->at, NULL, &IID_IShellItem, (void **)&from))) {
    IFileOpenDialog_SetFolder(d, from);
    IShellItem_Release(from);
  }
  if (a->kinds && *a->kinds) {
    COMDLG_FILTERSPEC kinds = {a->named && *a->named ? a->named : a->kinds, a->kinds};
    IFileOpenDialog_SetFileTypes(d, 1, &kinds);
  }
  AcquireSRWLockExclusive(&lock);
  bool on = !stop;
  if (on) shown = d;
  ReleaseSRWLockExclusive(&lock);
  hr = on ? IFileOpenDialog_Show(d, a->owner) : S_OK;
  AcquireSRWLockExclusive(&lock);
  shown = NULL;
  ReleaseSRWLockExclusive(&lock);
  if (on && SUCCEEDED(hr)) {
    IShellItemArray *all = NULL;
    DWORD n = 0;
    if (SUCCEEDED(IFileOpenDialog_GetResults(d, &all))) {
      IShellItemArray_GetCount(all, &n);
      for (DWORD i = 0; i < n; i++) {
        IShellItem *one = NULL;
        if (SUCCEEDED(IShellItemArray_GetItemAt(all, i, &one))) { answer(one); IShellItem_Release(one); }
      }
      IShellItemArray_Release(all);
    }
  }
  IFileOpenDialog_Release(d);
  // The person closed it, or ZLO did.
  return hr == HRESULT_FROM_WIN32(ERROR_CANCELLED) ? S_OK : hr;
}

static void ask_free(Ask *a) {
  free(a->title); free(a->at); free(a->named); free(a->kinds); free(a);
}

static DWORD WINAPI asking(void *arg) {
  Ask *a = arg;
  HRESULT hr = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
  if (SUCCEEDED(hr)) { hr = ask(a); CoUninitialize(); }
  ask_free(a);
  AcquireSRWLockExclusive(&lock);
  state = SUCCEEDED(hr) ? DONE : FAILED_TO;
  ReleaseSRWLockExclusive(&lock);
  return 0;
}

// The window it stands before: ZLO's own, found by its thread's process, as a worker knows of no host.
static BOOL CALLBACK mine(HWND w, LPARAM to) {
  DWORD pid = 0;
  GetWindowThreadProcessId(w, &pid);
  if (pid != GetCurrentProcessId() || !IsWindowVisible(w) || GetWindow(w, GW_OWNER)) return TRUE;
  *(HWND *)to = w;
  return FALSE;
}

uint64_t zlo_win_ask(uint32_t what, const uint8_t *title, size_t title_len, const uint8_t *at, size_t at_len, const uint8_t *named, size_t named_len, const uint8_t *kinds, size_t kinds_len) {
  AcquireSRWLockExclusive(&lock);
  bool taken = state != NONE;
  if (!taken) { state = OPEN; stop = false; said_len = 0; }
  ReleaseSRWLockExclusive(&lock);
  if (taken) return 0;
  Ask *a = calloc(1, sizeof *a);
  HANDLE t = NULL;
  if (a) {
    a->what = what;
    a->title = zlo_wide(title, title_len);
    a->at = zlo_wide_path(at, at_len);
    a->named = zlo_wide(named, named_len);
    a->kinds = zlo_wide(kinds, kinds_len);
    EnumWindows(mine, (LPARAM)&a->owner);
    t = CreateThread(NULL, 0, asking, a, 0, NULL);
  }
  if (t) { CloseHandle(t); return 1; }
  if (a) ask_free(a);
  AcquireSRWLockExclusive(&lock);
  state = NONE;
  ReleaseSRWLockExclusive(&lock);
  return 0;
}

// -1 while it stands, -2 when Windows could not show it, else how many bytes of paths, a line each.
int64_t zlo_win_answer(uint8_t *out, size_t cap) {
  int64_t n = -1;
  AcquireSRWLockExclusive(&lock);
  if (state == DONE || state == FAILED_TO) {
    n = state == FAILED_TO ? -2 : 0;
    if (n == 0 && said_len <= cap) { memcpy(out, said, said_len); n = (int64_t)said_len; }
    state = NONE;
  } else if (state == NONE) n = 0;
  ReleaseSRWLockExclusive(&lock);
  return n;
}

// Takes the dialog away.
void zlo_win_ask_end(void) {
  AcquireSRWLockExclusive(&lock);
  stop = true;
  IFileOpenDialog *d = shown;
  if (d) IFileOpenDialog_AddRef(d);
  ReleaseSRWLockExclusive(&lock);
  if (!d) return;
  IOleWindow *w = NULL;
  HWND at = NULL;
  if (SUCCEEDED(IFileOpenDialog_QueryInterface(d, &IID_IOleWindow, (void **)&w))) {
    if (SUCCEEDED(IOleWindow_GetWindow(w, &at)) && at) PostMessageW(at, WM_COMMAND, IDCANCEL, 0);
    IOleWindow_Release(w);
  }
  IFileOpenDialog_Release(d);
}

// --- the clipboard ---

enum { HAS_TEXT = 1, HAS_PICTURE = 2, HAS_FILES = 4 };

static UINT png(void) { return RegisterClipboardFormatW(L"PNG"); }

uint64_t zlo_win_clip_has(void) {
  uint64_t has = 0;
  if (IsClipboardFormatAvailable(CF_UNICODETEXT)) has |= HAS_TEXT;
  if (IsClipboardFormatAvailable(png()) || IsClipboardFormatAvailable(CF_DIBV5) || IsClipboardFormatAvailable(CF_DIB)) has |= HAS_PICTURE;
  if (IsClipboardFormatAvailable(CF_HDROP)) has |= HAS_FILES;
  return has;
}

// Another program may hold it for a moment.
static bool clip_open(void) {
  for (int i = 0; i < 20; i++) {
    if (OpenClipboard(NULL)) return true;
    Sleep(25);
  }
  return false;
}

int64_t zlo_win_clip_files(uint8_t *out, size_t cap) {
  if (!clip_open()) return 0;
  size_t len = 0;
  HDROP all = (HDROP)GetClipboardData(CF_HDROP);
  UINT n = all ? DragQueryFileW(all, 0xffffffffu, NULL, 0) : 0;
  for (UINT i = 0; i < n; i++) {
    UINT need = DragQueryFileW(all, i, NULL, 0);
    wchar_t *path = malloc(((size_t)need + 1) * sizeof *path);
    if (path && DragQueryFileW(all, i, path, need + 1) == need && len + 1 < cap) {
      for (wchar_t *c = path; *c; c++) if (*c == L'\\') *c = L'/';
      int64_t k = zlo_narrow(path, out + len, cap - len - 1);
      if (k > 0) { len += (size_t)k; out[len++] = '\n'; }
    }
    free(path);
  }
  CloseClipboard();
  return (int64_t)len;
}

// The bytes of a clipboard format, copied out.
static uint8_t *clip_bytes(UINT format, size_t *len) {
  HANDLE h = GetClipboardData(format);
  void *from = h ? GlobalLock(h) : NULL;
  if (!from) return NULL;
  *len = GlobalSize(h);
  uint8_t *out = *len && *len <= (512u << 20) ? malloc(*len) : NULL;
  if (out) memcpy(out, from, *len);
  GlobalUnlock(h);
  return out;
}

static bool write_whole(const wchar_t *path, const void *data, size_t len) {
  HANDLE f = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
  if (f == INVALID_HANDLE_VALUE) return false;
  const uint8_t *p = data;
  bool ok = true;
  while (ok && len) {
    DWORD n = 0, part = len > (1u << 24) ? 1u << 24 : (DWORD)len;
    ok = WriteFile(f, p, part, &n, NULL) && n;
    p += n;
    len -= n;
  }
  CloseHandle(f);
  if (!ok) DeleteFileW(path);
  return ok;
}

// A bitmap as the clipboard keeps it, written as PNG by Windows' own codecs. It is a file without its first
// header, which says where the pixels start.
static bool write_bitmap(const wchar_t *path, const uint8_t *dib, size_t len) {
  BITMAPINFOHEADER h;
  if (len < sizeof h) return false;
  memcpy(&h, dib, sizeof h);
  if (h.biSize < sizeof h || h.biSize > len) return false;
  uint64_t skip = h.biSize;
  if (h.biBitCount <= 8) skip += (uint64_t)(h.biClrUsed ? h.biClrUsed : 1u << h.biBitCount) * 4;
  else if (h.biCompression == BI_BITFIELDS && h.biSize == sizeof h) skip += 12;
  if (skip >= len || len > 0xffffff00u) return false;
  size_t whole = len + sizeof(BITMAPFILEHEADER);
  uint8_t *file = malloc(whole);
  if (!file) return false;
  BITMAPFILEHEADER f = {.bfType = 0x4d42, .bfSize = (DWORD)whole, .bfOffBits = (DWORD)(sizeof f + skip)};
  memcpy(file, &f, sizeof f);
  memcpy(file + sizeof f, dib, len);

  HRESULT com = CoInitializeEx(NULL, COINIT_MULTITHREADED);
  IWICImagingFactory *wic = NULL;
  IWICStream *in = NULL, *to = NULL;
  IWICBitmapDecoder *dec = NULL;
  IWICBitmapFrameDecode *frame = NULL;
  IWICBitmapEncoder *enc = NULL;
  IWICBitmapFrameEncode *page = NULL;
  bool ok = SUCCEEDED(CoCreateInstance(&CLSID_WICImagingFactory, NULL, CLSCTX_INPROC_SERVER, &IID_IWICImagingFactory, (void **)&wic)) &&
            SUCCEEDED(IWICImagingFactory_CreateStream(wic, &in)) && SUCCEEDED(IWICStream_InitializeFromMemory(in, file, (DWORD)whole)) &&
            SUCCEEDED(IWICImagingFactory_CreateDecoderFromStream(wic, (IStream *)in, NULL, WICDecodeMetadataCacheOnLoad, &dec)) &&
            SUCCEEDED(IWICBitmapDecoder_GetFrame(dec, 0, &frame)) &&
            SUCCEEDED(IWICImagingFactory_CreateStream(wic, &to)) && SUCCEEDED(IWICStream_InitializeFromFilename(to, path, GENERIC_WRITE)) &&
            SUCCEEDED(IWICImagingFactory_CreateEncoder(wic, &GUID_ContainerFormatPng, NULL, &enc)) &&
            SUCCEEDED(IWICBitmapEncoder_Initialize(enc, (IStream *)to, WICBitmapEncoderNoCache)) &&
            SUCCEEDED(IWICBitmapEncoder_CreateNewFrame(enc, &page, NULL)) && SUCCEEDED(IWICBitmapFrameEncode_Initialize(page, NULL)) &&
            SUCCEEDED(IWICBitmapFrameEncode_WriteSource(page, (IWICBitmapSource *)frame, NULL)) && SUCCEEDED(IWICBitmapFrameEncode_Commit(page)) &&
            SUCCEEDED(IWICBitmapEncoder_Commit(enc));
  if (page) IWICBitmapFrameEncode_Release(page);
  if (enc) IWICBitmapEncoder_Release(enc);
  if (to) IWICStream_Release(to);
  if (frame) IWICBitmapFrameDecode_Release(frame);
  if (dec) IWICBitmapDecoder_Release(dec);
  if (in) IWICStream_Release(in);
  if (wic) IWICImagingFactory_Release(wic);
  if (SUCCEEDED(com)) CoUninitialize();
  free(file);
  if (!ok) DeleteFileW(path);
  return ok;
}

// Into a new file of the person's own temporary folder, whose path it answers.
int64_t zlo_win_clip_picture(uint8_t *out, size_t cap) {
  wchar_t w[MAX_PATH + 64], dir[MAX_PATH + 1];
  GUID id;
  DWORD n = GetTempPathW(MAX_PATH + 1, dir);
  if (!n || n > MAX_PATH || FAILED(CoCreateGuid(&id))) return 0;
  swprintf(w, MAX_PATH + 64, L"%lszlo-pasted-%08lx%04x%04x.png", dir, (unsigned long)id.Data1, id.Data2, id.Data3);
  if (!clip_open()) return 0;
  size_t len = 0;
  bool is_png = true;
  uint8_t *data = clip_bytes(png(), &len);
  if (!data) {
    is_png = false;
    data = clip_bytes(CF_DIB, &len);
    if (!data) data = clip_bytes(CF_DIBV5, &len);
  }
  CloseClipboard();
  bool ok = data && (is_png ? write_whole(w, data, len) : write_bitmap(w, data, len));
  free(data);
  if (!ok) return 0;
  int64_t said = zlo_narrow(w, out, cap);
  if (said <= 0) DeleteFileW(w);
  return said;
}
