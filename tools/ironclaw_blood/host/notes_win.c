// Notifications on Windows: toasts, through the C side of WinRT. Windows shows them for a program it knows
// by an id; a line in the registry gives ZLO's its name and picture, so neither an installer nor a shortcut
// is needed for it. A press is told to this process while it runs; one on a toast left behind by a ZLO that
// has ended starts nothing.
#include "win.h"
#include "window.h"
#include <roapi.h>
#include <winstring.h>
#include <windows.ui.notifications.h>
#include <windows.data.xml.dom.h>
#include <stdio.h>

#define N(x) __x_ABI_CWindows_CUI_CNotifications_C##x
#define X(x) __x_ABI_CWindows_CData_CXml_CDom_C##x
typedef __FITypedEventHandler_2_Windows__CUI__CNotifications__CToastNotification_IInspectable Pressed;
typedef __FITypedEventHandler_2_Windows__CUI__CNotifications__CToastNotification_IInspectableVtbl PressedVtbl;

// As the SDK's headers give them; its libraries have none of them for C.
static const IID MANAGER = {0x50ac103f, 0xd235, 0x4598, {0xbb, 0xef, 0x98, 0xfe, 0x4d, 0x1a, 0x3a, 0xd4}};
static const IID MAKER = {0x04124b20, 0x82c6, 0x4229, {0xb1, 0x09, 0xfd, 0x9e, 0xd4, 0x66, 0x2b, 0x53}};
static const IID TAGGED = {0x9dfb9fd1, 0x143a, 0x490e, {0x90, 0xbf, 0xb9, 0xfb, 0xa7, 0x13, 0x2d, 0xe7}};
static const IID DOCUMENT = {0xf7f3a506, 0x1e87, 0x42d6, {0xbc, 0xfb, 0xb8, 0xc8, 0x09, 0xfa, 0x54, 0x94}};
static const IID READER = {0x6cd0e74e, 0xee65, 0x4489, {0x9e, 0xbf, 0xca, 0x43, 0xe8, 0x7b, 0xa6, 0x37}};
static const IID PRESSED = {0xab54de2d, 0x97d9, 0x5528, {0xb6, 0xad, 0x10, 0x5a, 0xfe, 0x15, 0x65, 0x30}};
static const IID ACTIVATED = {0xe3bf92f3, 0xc197, 0x436f, {0x82, 0x65, 0x06, 0x25, 0x82, 0x4f, 0x8d, 0xac}};

static wchar_t app[64] = L"ZLO";
static SRWLOCK lock = SRWLOCK_INIT;

// What was pressed and not yet heard.
enum { WAITING = 16, SAID = 512 };
static struct { char said[SAID]; size_t len; } presses[WAITING];
static int first, waiting;

// The toasts that were shown stay referenced for as long as they may be pressed.
enum { KEPT = 32 };
static N(IToastNotification) *kept[KEPT];
static int next_kept;

typedef struct {
  Pressed face;
  LONG refs;
  size_t tag_len;
  char tag[256];
} Hand;

static HRESULT STDMETHODCALLTYPE hand_ask(Pressed *me, REFIID iid, void **out) {
  // `IID_IUnknown`, `IAgileObject` or the handler itself: all of them are this.
  static const IID AGILE = {0x94ea2b94, 0xe9cc, 0x49e0, {0xc0, 0xff, 0xee, 0x64, 0xca, 0x8f, 0x5b, 0x90}};
  if (IsEqualIID(iid, &IID_IUnknown) || IsEqualIID(iid, &AGILE) || IsEqualIID(iid, &PRESSED)) {
    *out = me;
    me->lpVtbl->AddRef(me);
    return S_OK;
  }
  *out = NULL;
  return E_NOINTERFACE;
}
static ULONG STDMETHODCALLTYPE hand_more(Pressed *me) { return (ULONG)InterlockedIncrement(&((Hand *)me)->refs); }
static ULONG STDMETHODCALLTYPE hand_less(Pressed *me) {
  LONG n = InterlockedDecrement(&((Hand *)me)->refs);
  if (n == 0) free(me);
  return (ULONG)n;
}

static HRESULT STDMETHODCALLTYPE hand_pressed(Pressed *me, N(IToastNotification) *toast, IInspectable *what) {
  (void)toast;
  Hand *h = (Hand *)me;
  char word[64] = "default";
  size_t len = 7;
  N(IToastActivatedEventArgs) *args = NULL;
  if (what && SUCCEEDED(IInspectable_QueryInterface(what, &ACTIVATED, (void **)&args))) {
    HSTRING said = NULL;
    if (SUCCEEDED(args->lpVtbl->get_Arguments(args, &said))) {
      int64_t n = zlo_narrow(WindowsGetStringRawBuffer(said, NULL), (uint8_t *)word, sizeof word);
      if (n > 0) len = (size_t)n;
      WindowsDeleteString(said);
    }
    args->lpVtbl->Release(args);
  }
  AcquireSRWLockExclusive(&lock);
  if (waiting < WAITING && h->tag_len + 1 + len <= SAID) {
    int at = (first + waiting++) % WAITING;
    memcpy(presses[at].said, h->tag, h->tag_len);
    presses[at].said[h->tag_len] = '\n';
    memcpy(presses[at].said + h->tag_len + 1, word, len);
    presses[at].len = h->tag_len + 1 + len;
  }
  ReleaseSRWLockExclusive(&lock);
  zlo_window_ring();
  return S_OK;
}

static PressedVtbl hand_table = {hand_ask, hand_more, hand_less, hand_pressed};

static bool ready(void) {
  HRESULT hr = RoInitialize(RO_INIT_SINGLETHREADED);
  return SUCCEEDED(hr) || hr == RPC_E_CHANGED_MODE;
}

static void *factory(const wchar_t *class, REFIID iid) {
  HSTRING_HEADER head;
  HSTRING name;
  void *out = NULL;
  if (FAILED(WindowsCreateStringReference(class, (UINT32)wcslen(class), &head, &name))) return NULL;
  return SUCCEEDED(RoGetActivationFactory(name, iid, &out)) ? out : NULL;
}

static N(IToastNotifier) *notifier(void) {
  N(IToastNotificationManagerStatics) *all = factory(L"Windows.UI.Notifications.ToastNotificationManager", &MANAGER);
  if (!all) return NULL;
  HSTRING_HEADER head;
  HSTRING id;
  N(IToastNotifier) *out = NULL;
  if (SUCCEEDED(WindowsCreateStringReference(app, (UINT32)wcslen(app), &head, &id)) && FAILED(all->lpVtbl->CreateToastNotifierWithId(all, id, &out))) out = NULL;
  all->lpVtbl->Release(all);
  return out;
}

// The name and the picture its toasts carry; `icon` is a PNG.
void zlo_win_notes_name(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len) {
  bool light = id_len == 9 && memcmp(id, "zlo-light", 9) == 0;
  wcscpy(app, light ? L"ZLO.Light" : L"ZLO");
  wchar_t key[128], *picture = zlo_wide_path(icon, icon_len);
  swprintf(key, 128, L"Software\\Classes\\AppUserModelId\\%ls", app);
  const wchar_t *name = light ? L"ZLO Light" : L"ZLO";
  RegSetKeyValueW(HKEY_CURRENT_USER, key, L"DisplayName", REG_SZ, name, (DWORD)((wcslen(name) + 1) * sizeof *name));
  if (picture && *picture) RegSetKeyValueW(HKEY_CURRENT_USER, key, L"IconUri", REG_SZ, picture, (DWORD)((wcslen(picture) + 1) * sizeof *picture));
  free(picture);
}

uint64_t zlo_window_notes(void) {
  if (!ready()) return 0;
  N(IToastNotifier) *to = notifier();
  if (!to) return 0;
  N(NotificationSetting) is = 0;
  bool on = SUCCEEDED(to->lpVtbl->get_Setting(to, &is)) && is == NotificationSetting_Enabled;
  to->lpVtbl->Release(to);
  return on ? 1 : 0;
}

typedef struct { wchar_t *s; size_t len, cap; bool full; } Text;

static void add(Text *t, const wchar_t *s, size_t n) {
  if (t->len + n + 1 > t->cap) {
    size_t cap = (t->len + n + 1) * 2;
    wchar_t *more = realloc(t->s, cap * sizeof *more);
    if (!more) { t->full = true; return; }
    t->s = more;
    t->cap = cap;
  }
  memcpy(t->s + t->len, s, n * sizeof *s);
  t->len += n;
  t->s[t->len] = 0;
}
static void put(Text *t, const wchar_t *s) { add(t, s, wcslen(s)); }

// Words between tags or in quotes. What XML has no way to write is left out.
static void words(Text *t, const uint8_t *s, size_t n) {
  wchar_t *w = zlo_wide(s, n);
  for (wchar_t *c = w; c && *c; c++) {
    if (*c == L'&') put(t, L"&amp;");
    else if (*c == L'<') put(t, L"&lt;");
    else if (*c == L'>') put(t, L"&gt;");
    else if (*c == L'"') put(t, L"&quot;");
    else if (*c == L'\n') put(t, L"&#10;");
    else if (*c >= L' ' && *c != 0xfffe && *c != 0xffff) add(t, c, 1);
  }
  free(w);
}

// A toast's own tag may be short only: this one stands for ZLO's.
static void short_tag(const uint8_t *tag, size_t len, wchar_t out[17]) {
  uint64_t h = 0xcbf29ce484222325ull;
  for (size_t i = 0; i < len; i++) h = (h ^ tag[i]) * 0x100000001b3ull;
  swprintf(out, 17, L"%016llx", (unsigned long long)h);
}

static X(IXmlDocument) *document(const Text *t) {
  HSTRING_HEADER head;
  HSTRING class, xml;
  IInspectable *made = NULL;
  X(IXmlDocument) *doc = NULL;
  X(IXmlDocumentIO) *io = NULL;
  const wchar_t *name = L"Windows.Data.Xml.Dom.XmlDocument";
  if (FAILED(WindowsCreateStringReference(name, (UINT32)wcslen(name), &head, &class)) || FAILED(RoActivateInstance(class, &made))) return NULL;
  bool ok = SUCCEEDED(IInspectable_QueryInterface(made, &READER, (void **)&io)) && SUCCEEDED(WindowsCreateStringReference(t->s, (UINT32)t->len, &head, &xml)) &&
            SUCCEEDED(io->lpVtbl->LoadXml(io, xml)) && SUCCEEDED(IInspectable_QueryInterface(made, &DOCUMENT, (void **)&doc));
  if (io) io->lpVtbl->Release(io);
  IInspectable_Release(made);
  return ok ? doc : NULL;
}

uint64_t zlo_window_note(const uint8_t *tag, size_t tag_len, const uint8_t *title, size_t title_len, const uint8_t *body, size_t body_len, const uint8_t *buttons, size_t buttons_len) {
  if (!ready() || tag_len > sizeof ((Hand *)0)->tag) return 0;
  Text t = {0};
  put(&t, L"<toast launch=\"default\"><visual><binding template=\"ToastGeneric\"><text>");
  words(&t, title, title_len);
  put(&t, L"</text><text>");
  words(&t, body, body_len);
  put(&t, L"</text></binding></visual>");
  if (buttons_len) {
    put(&t, L"<actions>");
    size_t from = 0;
    for (int i = 0; from < buttons_len && i < 5; i++) {
      size_t to = from;
      while (to < buttons_len && buttons[to] != '\n') to++;
      wchar_t place[96];
      swprintf(place, 96, L"<action activationType=\"foreground\" arguments=\"%d\" content=\"", i);
      put(&t, place);
      words(&t, buttons + from, to - from);
      put(&t, L"\"/>");
      from = to + 1;
    }
    put(&t, L"</actions>");
  }
  // ZLO has sounds of its own.
  put(&t, L"<audio silent=\"true\"/></toast>");
  uint64_t shown = 0;
  X(IXmlDocument) *doc = t.full ? NULL : document(&t);
  N(IToastNotificationFactory) *maker = doc ? factory(L"Windows.UI.Notifications.ToastNotification", &MAKER) : NULL;
  N(IToastNotification) *toast = NULL;
  N(IToastNotifier) *to = notifier();
  Hand *hand = calloc(1, sizeof *hand);
  if (maker && to && hand && SUCCEEDED(maker->lpVtbl->CreateToastNotification(maker, doc, &toast))) {
    hand->face.lpVtbl = &hand_table;
    hand->refs = 1;
    hand->tag_len = tag_len;
    memcpy(hand->tag, tag, tag_len);
    EventRegistrationToken token;
    toast->lpVtbl->add_Activated(toast, &hand->face, &token);
    N(IToastNotification2) *more = NULL;
    if (SUCCEEDED(toast->lpVtbl->QueryInterface(toast, &TAGGED, (void **)&more))) {
      wchar_t brief[17];
      HSTRING_HEADER head;
      HSTRING name;
      short_tag(tag, tag_len, brief);
      if (SUCCEEDED(WindowsCreateStringReference(brief, 16, &head, &name))) more->lpVtbl->put_Tag(more, name);
      more->lpVtbl->Release(more);
    }
    if (SUCCEEDED(to->lpVtbl->Show(to, toast))) {
      shown = 1;
      if (kept[next_kept]) kept[next_kept]->lpVtbl->Release(kept[next_kept]);
      kept[next_kept] = toast;
      next_kept = (next_kept + 1) % KEPT;
      toast = NULL;
    }
    hand->face.lpVtbl->Release(&hand->face);
    hand = NULL;
  }
  free(hand);
  if (toast) toast->lpVtbl->Release(toast);
  if (to) to->lpVtbl->Release(to);
  if (maker) maker->lpVtbl->Release(maker);
  if (doc) doc->lpVtbl->Release(doc);
  free(t.s);
  return shown;
}

int64_t zlo_window_pressed(uint8_t *out, size_t cap) {
  int64_t n = 0;
  AcquireSRWLockExclusive(&lock);
  if (waiting && presses[first].len <= cap) {
    n = (int64_t)presses[first].len;
    memcpy(out, presses[first].said, (size_t)n);
    first = (first + 1) % WAITING;
    waiting--;
  }
  ReleaseSRWLockExclusive(&lock);
  return n;
}
