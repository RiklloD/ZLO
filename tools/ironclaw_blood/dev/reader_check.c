// What the toolkit tells a screen reader on Linux (vendor/blood/pkg/ui/linux/a11y_linux.c), asked as a reader asks it: over a
// bus of its own (`dev/reader-check` starts one), with a small tree of a window by hand.
#include "../vendor/blood/pkg/ui/linux/a11y_linux.c"

static int bad, asked_for;
static uint64_t asked_of;
static DBusConnection *bus;
static char heard[8192];
static char program[128];

#define HOLDS(what, ...) do { if (!(what)) { bad++; printf("FAILED %d: %s ", __LINE__, #what); printf("" __VA_ARGS__); printf("\n"); } } while (0)

static void act(void *ctx, uint32_t what, uint64_t id) { (void)ctx; asked_for = (int)what; asked_of = id; }
static void size(void *ctx, float *w, float *h) { (void)ctx; *w = 800.0f; *h = 600.0f; }
static void place(void *ctx, float *scale, int32_t *x, int32_t *y) { (void)ctx; *scale = 1.0f; *x = 100; *y = 50; }

// The registry the program reports to, and everything it tells of itself.
static DBusHandlerResult hear(DBusConnection *c, DBusMessage *m, void *ctx) {
    (void)ctx;
    if (dbus_message_is_method_call(m, FACE("Socket"), "Embed")) {
        snprintf(program, sizeof(program), "%s", dbus_message_get_sender(m));
        DBusMessage *out = dbus_message_new_method_return(m);
        DBusMessageIter it, pair;
        const char *name = dbus_bus_get_unique_name(c), *path = ROOT "root";
        dbus_message_iter_init_append(out, &it);
        dbus_message_iter_open_container(&it, DBUS_TYPE_STRUCT, NULL, &pair);
        put(&pair, DBUS_TYPE_STRING, &name);
        put(&pair, DBUS_TYPE_OBJECT_PATH, &path);
        dbus_message_iter_close_container(&it, &pair);
        dbus_connection_send(c, out, NULL);
        dbus_message_unref(out);
        return DBUS_HANDLER_RESULT_HANDLED;
    }
    if (dbus_message_get_type(m) == DBUS_MESSAGE_TYPE_SIGNAL && dbus_message_get_interface(m) && strstr(dbus_message_get_interface(m), "a11y")) {
        DBusMessageIter it, v;
        const char *detail = "", *words = "";
        dbus_int32_t a = 0, b = 0;
        dbus_message_iter_init(m, &it);
        dbus_message_iter_get_basic(&it, &detail);
        dbus_message_iter_next(&it); dbus_message_iter_get_basic(&it, &a);
        dbus_message_iter_next(&it); dbus_message_iter_get_basic(&it, &b);
        dbus_message_iter_next(&it); dbus_message_iter_recurse(&it, &v);
        if (dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_STRING) dbus_message_iter_get_basic(&v, &words);
        size_t n = strlen(heard);
        snprintf(heard + n, sizeof(heard) - n, "%s %s:%s %d %d '%s'\n", strrchr(dbus_message_get_path(m), '/') + 1, dbus_message_get_member(m), detail, a, b, words);
    }
    return DBUS_HANDLER_RESULT_NOT_YET_HANDLED;
}

static void listen_for(int ms) { for (int t = 0; t < ms; t += 5) { dbus_connection_read_write(bus, 5); while (dbus_connection_dispatch(bus) == DBUS_DISPATCH_DATA_REMAINS) { } } }

// Asks `id` (0 the window, -1 the program) and gives the answer; the caller lets it go.
static DBusMessage *want(long long id, const char *face, const char *member, int type, const void *arg, int type2, const void *arg2) {
    char path[96];
    if (id < 0) snprintf(path, sizeof(path), ROOT "root"); else if (id == 0) snprintf(path, sizeof(path), ROOT "window"); else snprintf(path, sizeof(path), ROOT "%lld", id);
    DBusMessage *m = dbus_message_new_method_call(program, path, face, member);
    DBusMessageIter it;
    dbus_message_iter_init_append(m, &it);
    if (type) put(&it, type, arg);
    if (type2) put(&it, type2, arg2);
    DBusPendingCall *wait = NULL;
    dbus_connection_send_with_reply(bus, m, &wait, 3000);
    dbus_message_unref(m);
    while (wait && !dbus_pending_call_get_completed(wait)) listen_for(5);
    DBusMessage *got = wait ? dbus_pending_call_steal_reply(wait) : NULL;
    if (wait) dbus_pending_call_unref(wait);
    return got;
}

static char *prop(long long id, const char *face, const char *name) {
    static char out[4][2048];
    static int turn_;
    char *to = out[turn_++ & 3];
    to[0] = 0;
    DBusMessage *got = want(id, "org.freedesktop.DBus.Properties", "Get", DBUS_TYPE_STRING, &face, DBUS_TYPE_STRING, &name);
    DBusMessageIter it, v;
    if (got && dbus_message_get_type(got) == DBUS_MESSAGE_TYPE_METHOD_RETURN && dbus_message_iter_init(got, &it) && dbus_message_iter_get_arg_type(&it) == DBUS_TYPE_VARIANT) {
        dbus_message_iter_recurse(&it, &v);
        if (dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_STRING) { const char *s; dbus_message_iter_get_basic(&v, &s); snprintf(to, 2048, "%s", s); }
        if (dbus_message_iter_get_arg_type(&v) == DBUS_TYPE_INT32) { dbus_int32_t n; dbus_message_iter_get_basic(&v, &n); snprintf(to, 2048, "%d", n); }
    }
    if (got) dbus_message_unref(got);
    return to;
}
static char *name(long long id) { return prop(id, FACE("Accessible"), "Name"); }
static char *said_of(long long id) { return prop(id, FACE("Accessible"), "Description"); }

static uint32_t role(long long id) {
    DBusMessage *got = want(id, FACE("Accessible"), "GetRole", 0, NULL, 0, NULL);
    dbus_uint32_t r = 0;
    if (got) { dbus_message_get_args(got, NULL, DBUS_TYPE_UINT32, &r, DBUS_TYPE_INVALID); dbus_message_unref(got); }
    return r;
}
static bool is(long long id, int state) {
    DBusMessage *got = want(id, FACE("Accessible"), "GetState", 0, NULL, 0, NULL);
    dbus_uint32_t *w = NULL; int n = 0;
    bool yes = got && dbus_message_get_args(got, NULL, DBUS_TYPE_ARRAY, DBUS_TYPE_UINT32, &w, &n, DBUS_TYPE_INVALID) && n == 2 && (w[state / 32] >> (state % 32) & 1u);
    if (got) dbus_message_unref(got);
    return yes;
}
// The children of `id`, as "7 8 9".
static char *kids(long long id) {
    static char out[512];
    out[0] = 0;
    DBusMessage *got = want(id, FACE("Accessible"), "GetChildren", 0, NULL, 0, NULL);
    DBusMessageIter it, list, pair;
    if (got && dbus_message_iter_init(got, &it) && dbus_message_iter_get_arg_type(&it) == DBUS_TYPE_ARRAY)
        for (dbus_message_iter_recurse(&it, &list); dbus_message_iter_get_arg_type(&list) == DBUS_TYPE_STRUCT; dbus_message_iter_next(&list)) {
            const char *p;
            dbus_message_iter_recurse(&list, &pair); dbus_message_iter_next(&pair); dbus_message_iter_get_basic(&pair, &p);
            size_t n = strlen(out);
            snprintf(out + n, sizeof(out) - n, "%s%s", n ? " " : "", strrchr(p, '/') + 1);
        }
    if (got) dbus_message_unref(got);
    return out;
}
static dbus_int32_t number(long long id, const char *face, const char *member, int type, const void *arg) {
    DBusMessage *got = want(id, face, member, type, arg, 0, NULL);
    dbus_int32_t n = -9;
    if (got) { if (!dbus_message_get_args(got, NULL, DBUS_TYPE_INT32, &n, DBUS_TYPE_INVALID)) n = -9; dbus_message_unref(got); }
    return n;
}
static bool yes(long long id, const char *face, const char *member, int type, const void *arg) {
    DBusMessage *got = want(id, face, member, type, arg, 0, NULL);
    dbus_bool_t y = FALSE;
    if (got) { dbus_message_get_args(got, NULL, DBUS_TYPE_BOOLEAN, &y, DBUS_TYPE_INVALID); dbus_message_unref(got); }
    return y;
}

// ---- the window ----

static uint8_t words[4096];
static uint32_t used;
static UiA11yNode node(uint64_t id, uint64_t parent, uint32_t what, const char *label, const char *value, uint32_t flags, float x, float y, float w, float h) {
    UiA11yNode n = { .id = id, .parent = parent };
    n.role = (__typeof__(n.role))what;
    n.flags = (__typeof__(n.flags))flags;
    n.label_at = used; n.label_len = (uint32_t)strlen(label); memcpy(words + used, label, n.label_len); used += n.label_len;
    n.value_at = used; n.value_len = (uint32_t)strlen(value); memcpy(words + used, value, n.value_len); used += n.value_len;
    n.x = x; n.y = y; n.w = w; n.h = h;
    return n;
}
#define TELL(a, list, removed, n_removed, focus, moved) HOLDS(ui_linux_a11y_update(a, list, sizeof(list) / sizeof(*list), removed, n_removed, words, used, focus, moved))

enum { PAGE = 1, TITLE, SAVE, SAVE_WORDS, NOTE, FACT, FACT_NAME, FACT_VALUE, ROW, ROW_WORDS, TICK, PAINTED, EMPTY, INNER, LATE = 40 };

int main(void) {
    const char *at = getenv("AT_SPI_BUS_ADDRESS");
    bus = at ? dbus_connection_open_private(at, NULL) : NULL;
    if (!bus || !dbus_bus_register(bus, NULL)) { printf("no bus to ask on: run dev/reader-check\n"); return 1; }
    dbus_connection_set_exit_on_disconnect(bus, FALSE);
    dbus_connection_add_filter(bus, hear, NULL, NULL);
    dbus_bus_request_name(bus, FACE("Registry"), 0, NULL);
    dbus_bus_add_match(bus, "type='signal'", NULL);
    UiLinuxA11y *a = ui_linux_a11y_create("ZLO", (UiLinuxA11yHost){ .act = act, .size = size, .place = place, .active = true });
    UiA11yNode all[] = {
        node(PAGE, 0, UI_A11Y_ROLE_GROUP, "", "", 0, 10, 10, 700, 500),
        node(TITLE, PAGE, UI_A11Y_ROLE_HEADING, "Beds", "", 0, 0, 0, 100, 20),
        node(SAVE, PAGE, UI_A11Y_ROLE_BUTTON, "Save", "\xE2\x81\xA0Save it now", UI_A11Y_FLAG_EXPANDED, 0, 30, 80, 20),
        node(SAVE_WORDS, PAGE, UI_A11Y_ROLE_LABEL, "Save", "", 0, 10, 32, 40, 16),
        node(NOTE, PAGE, UI_A11Y_ROLE_TEXT_FIELD, "Note", "gr\xC3\xBC\xC3\x9F dich", UI_A11Y_FLAG_LINES, 0, 60, 200, 40),
        node(FACT, PAGE, UI_A11Y_ROLE_GROUP, "", "Branch: main", 0, 0, 110, 200, 20),
        node(FACT_NAME, FACT, UI_A11Y_ROLE_GROUP, "", "BRANCH", 0, 0, 0, 50, 20),
        node(FACT_VALUE, FACT, UI_A11Y_ROLE_LABEL, "main", "", 0, 60, 0, 50, 20),
        node(ROW, PAGE, UI_A11Y_ROLE_BUTTON, "", "", 0, 0, 140, 200, 20),
        node(ROW_WORDS, ROW, UI_A11Y_ROLE_LABEL, "Drag me", "", 0, 5, 0, 60, 20),
        node(TICK, PAGE, UI_A11Y_ROLE_SWITCH, "Wrap lines", "", UI_A11Y_FLAG_CHECKED, 0, 170, 40, 20),
        node(PAINTED, PAGE, UI_A11Y_ROLE_GROUP, "", "Nothing waits on you", 0, 0, 200, 200, 20),
        node(EMPTY, PAGE, UI_A11Y_ROLE_GROUP, "", "", 0, 0, 900, 200, 20),
        node(INNER, EMPTY, UI_A11Y_ROLE_LABEL, "Below the window", "", 0, 0, 0, 200, 20),
    };
    // Bytes 1 on: the caret after "grü", the other end of what is selected at the beginning.
    all[4].pos_in_set = 5; all[4].set_size = 1;
    TELL(a, all, NULL, 0, 0, false);
    for (int i = 0; i < 400 && !program[0]; i++) listen_for(5);
    HOLDS(program[0], "the program never came");
    if (!program[0]) return 1;
    listen_for(100);

    HOLDS(role(-1) == ROLE_APPLICATION && role(0) == ROLE_FRAME && strcmp(name(0), "ZLO") == 0 && is(0, ST_ACTIVE));
    // Boxes that only lay out, words said twice and rows without a name are passed over.
    HOLDS(strcmp(kids(0), "2 3 5 6 10 11 12 14") == 0, "%s", kids(0));
    HOLDS(strcmp(kids(FACT), "") == 0, "%s", kids(FACT));
    HOLDS(role(TITLE) == ROLE_HEADING && role(SAVE) == ROLE_BUTTON && role(NOTE) == ROLE_ENTRY && role(FACT) == ROLE_PANEL && role(TICK) == ROLE_TOGGLE && role(PAINTED) == ROLE_LABEL);
    HOLDS(strcmp(name(SAVE), "Save") == 0 && strcmp(said_of(SAVE), "Save it now") == 0 && is(SAVE, ST_EXPANDED) && is(SAVE, ST_FOCUSABLE), "%s, %s", name(SAVE), said_of(SAVE));
    HOLDS(strcmp(name(PAINTED), "Nothing waits on you") == 0 && strcmp(name(FACT), "Branch: main") == 0);
    HOLDS(is(TICK, ST_CHECKED) && is(TICK, ST_CHECKABLE));
    HOLDS(is(ROW_WORDS, ST_SHOWING) && !is(INNER, ST_SHOWING));
    // A field: its caret and what is selected in letters, where the toolkit counts bytes.
    HOLDS(is(NOTE, ST_EDITABLE) && is(NOTE, ST_MULTI_LINE) && !is(NOTE, ST_SINGLE_LINE) && strcmp(name(NOTE), "Note") == 0);
    HOLDS(strcmp(prop(NOTE, FACE("Text"), "CaretOffset"), "3") == 0 && strcmp(prop(NOTE, FACE("Text"), "CharacterCount"), "9") == 0);
    HOLDS(number(NOTE, FACE("Text"), "GetNSelections", 0, NULL) == 1);
    {
        dbus_int32_t from = 2, to = 4;
        DBusMessage *got = want(NOTE, FACE("Text"), "GetText", DBUS_TYPE_INT32, &from, DBUS_TYPE_INT32, &to);
        const char *t = "";
        HOLDS(got && dbus_message_get_args(got, NULL, DBUS_TYPE_STRING, &t, DBUS_TYPE_INVALID) && strcmp(t, "\xC3\xBC\xC3\x9F") == 0, "%s", t);
        if (got) dbus_message_unref(got);
        // Numbers from outside reach no byte beyond the text.
        for (int i = 0; i < 5; i++) {
            static const dbus_int32_t odd[5][2] = { { -5, -1 }, { 90, 100 }, { INT32_MIN, INT32_MAX }, { 5, 2 }, { INT32_MAX, INT32_MIN } };
            got = want(NOTE, FACE("Text"), "GetText", DBUS_TYPE_INT32, &odd[i][0], DBUS_TYPE_INT32, &odd[i][1]);
            HOLDS(got); if (got) dbus_message_unref(got);
            dbus_uint32_t unit = (dbus_uint32_t)i;
            got = want(NOTE, FACE("Text"), "GetStringAtOffset", DBUS_TYPE_INT32, &odd[i][0], DBUS_TYPE_UINT32, &unit);
            HOLDS(got); if (got) dbus_message_unref(got);
            (void)number(0, FACE("Accessible"), "GetChildAtIndex", DBUS_TYPE_INT32, &odd[i][0]);
        }
    }
    // Asked wrongly, or of something that is not there, it says so and goes on.
    { DBusMessage *got = want(77, FACE("Accessible"), "GetRole", 0, NULL, 0, NULL); HOLDS(got && dbus_message_get_type(got) == DBUS_MESSAGE_TYPE_ERROR); if (got) dbus_message_unref(got); }
    { DBusMessage *got = want(SAVE, FACE("Component"), "GetExtents", 0, NULL, 0, NULL); HOLDS(got && dbus_message_get_type(got) == DBUS_MESSAGE_TYPE_ERROR); if (got) dbus_message_unref(got); }

    // What a reader does.
    dbus_int32_t first = 0;
    HOLDS(yes(SAVE, FACE("Action"), "DoAction", DBUS_TYPE_INT32, &first) && asked_for == UI_A11Y_ACT_PRESS && asked_of == SAVE);
    HOLDS(yes(NOTE, FACE("Component"), "GrabFocus", 0, NULL) && asked_for == UI_A11Y_ACT_FOCUS && asked_of == NOTE);
    asked_for = 0;
    HOLDS(!yes(TITLE, FACE("Component"), "GrabFocus", 0, NULL) && asked_for == 0);

    // What changes is told, once.
    heard[0] = 0;
    used = 0;
    UiA11yNode later[] = {
        node(SAVE, PAGE, UI_A11Y_ROLE_BUTTON, "Saved", "", 0, 0, 30, 80, 20),
        node(NOTE, PAGE, UI_A11Y_ROLE_TEXT_FIELD, "Note", "gr\xC3\xBC\xC3\x9F euch", UI_A11Y_FLAG_LINES, 0, 60, 200, 40),
        node(TICK, PAGE, UI_A11Y_ROLE_SWITCH, "Wrap lines", "", 0, 0, 170, 40, 20),
        node(LATE, PAGE, UI_A11Y_ROLE_LABEL, "New here", "", 0, 0, 185, 40, 15),
        node(PAINTED, PAGE, UI_A11Y_ROLE_GROUP, "", "One waits on you", 0, 0, 200, 200, 20),
    };
    later[1].pos_in_set = later[1].set_size = 12;
    uint64_t left[] = { TITLE };
    TELL(a, later, left, 1, NOTE, true);
    ui_linux_a11y_active(a, false);
    HOLDS(ui_linux_a11y_announce(a, (const uint8_t *)"Two new", 7, true));
    listen_for(200);
    static const char *const told[] = {
        "window ChildrenChanged:remove 0 0", "2 StateChanged:defunct 1", "3 StateChanged:expanded 0", "3 PropertyChange:accessible-name 0 0 'Saved'",
        "5 TextChanged:delete 5 2 'di'", "5 TextChanged:insert 5 2 'eu'", "5 TextCaretMoved: 9", "5 StateChanged:focused 1", "11 StateChanged:checked 0",
        "window ChildrenChanged:add 5 0", "12 PropertyChange:accessible-name 0 0 'One waits on you'", "window Deactivate:", "window StateChanged:active 0", "window Announcement: 1 0 'Two new'",
    };
    for (size_t i = 0; i < sizeof(told) / sizeof(*told); i++) {
        const char *one = strstr(heard, told[i]);
        HOLDS(one, "\"%s\" is not in\n%s", told[i], heard);
        HOLDS(!one || !strstr(one + 1, told[i]), "\"%s\" was told twice", told[i]);
    }
    HOLDS(strcmp(kids(0), "3 5 6 10 11 40 12 14") == 0, "%s", kids(0));
    HOLDS(is(NOTE, ST_FOCUSED) && !is(TICK, ST_CHECKED) && !is(0, ST_ACTIVE));

    // The bus goes away under it.
    ui_linux_a11y_destroy(a);
    dbus_connection_close(bus);
    dbus_connection_unref(bus);
    printf(bad ? "%d failed\n" : "all as a screen reader needs it\n", bad);
    return bad != 0;
}
