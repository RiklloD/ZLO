// ZLO Game Bridge for Unity (2021.3 or newer). Compiled only in the editor and in development builds.
//
// It links when ZLO asked for it: `zlo_game action=play` writes zlo/local/link.json, and Play mode reads it.
//
//   ZLO.Tune("Jump/height", 12f, max: 40)      a number to turn while playing; read it every frame
//   ZLO.Event("hit", "Knight hits Rat for 12")
//   [ZloEntity] on a MonoBehaviour             makes it an entity; without any, every visible one is
//   IZloState { string Save(); void Load(string) }   state to go back to
using System;
using System.Collections;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using UnityEngine;
using UnityEngine.Networking;
using UnityEngine.SceneManagement;

[AttributeUsage(AttributeTargets.Class)]
public sealed class ZloEntityAttribute : Attribute { }

public interface IZloState { string Save(); void Load(string state); }

public static class ZLO
{
    sealed class Param { public string name; public float value, first, min, max; public string unit; }
    static readonly Dictionary<string, Param> Params = new Dictionary<string, Param>();
    internal static bool ParamsChanged;

    public static float Tune(string name, float value, float? min = null, float? max = null, string unit = "")
    {
        if (Params.TryGetValue(name, out var p)) return p.value;
        var size = Mathf.Approximately(value, 0) ? 1 : Mathf.Abs(value);
        Params[name] = new Param { name = name, value = value, first = value, min = min ?? (value < 0 ? -size * 3 : 0), max = max ?? size * 3, unit = unit };
        ParamsChanged = true;
        return value;
    }

    public static void Event(string kind, string text = null, string level = "info")
    {
        if (ZloBridge.One) ZloBridge.One.Say($"{{\"t\":\"event\",\"at\":{Json.Num(ZloBridge.At)},\"kind\":{Json.Str(kind)},\"text\":{Json.Str(text ?? kind)},\"level\":{Json.Str(level)}}}");
    }

    internal static void Turn(string name, object value)
    {
        if (Params.TryGetValue(name, out var p) && value != null) { p.value = Convert.ToSingle(value, CultureInfo.InvariantCulture); ParamsChanged = true; }
    }
    internal static void Reset(HashSet<string> only) { foreach (var p in Params.Values) if (only == null || only.Contains(p.name)) p.value = p.first; ParamsChanged = true; }
    internal static void Settle(IEnumerable<string> names) { foreach (var n in names) if (Params.TryGetValue(n, out var p)) p.first = p.value; ParamsChanged = true; }
    internal static string List() => "[" + string.Join(",", Params.Values.Select(p =>
    {
        var cut = p.name.LastIndexOfAny(new[] { '/', '.' });
        return $"{{\"name\":{Json.Str(p.name)},\"group\":{Json.Str(cut > 0 ? p.name.Substring(0, cut) : "Game")},\"label\":{Json.Str(p.name.Substring(cut + 1))},\"kind\":\"number\",\"value\":{Json.Num(p.value)},\"default\":{Json.Num(p.first)},\"min\":{Json.Num(p.min)},\"max\":{Json.Num(p.max)},\"step\":{Json.Num((p.max - p.min) / 200)},\"unit\":{Json.Str(p.unit)}}}";
    })) + "]";
}

public sealed class ZloBridge : MonoBehaviour
{
    internal static ZloBridge One;
    internal static double At => One ? One.frame * 1000.0 / 60.0 : 0;

    string url, key;
    readonly List<string> queue = new List<string>();
    readonly List<float> costs = new List<float>();
    long frame;
    int steps;
    bool over, sending, filming;
    float measured, filmed, streamUntil, kept, speed = 1;
    int wide = 480; float fps = 30;
    readonly List<long> shots = new List<long>();
    readonly List<(long at, Action does)> due = new List<(long, Action)>();
    string scene = "";

    [RuntimeInitializeOnLoadMethod(RuntimeInitializeLoadType.AfterSceneLoad)]
    static void Begin()
    {
        var link = Environment.GetEnvironmentVariable("ZLO_GAME_LINK");
        var key = Environment.GetEnvironmentVariable("ZLO_GAME_KEY");
        var file = Path.Combine(Directory.GetParent(Application.dataPath).FullName, "zlo", "local", "link.json");
        if (string.IsNullOrEmpty(key) && File.Exists(file) && Json.Read(File.ReadAllText(file)) is Dictionary<string, object> given)
        {
            link = given.TryGetValue("link", out var l) ? l as string : null;
            key = given.TryGetValue("key", out var k) ? k as string : null;
        }
        // Only this computer: the link carries the game's whole state.
        if (string.IsNullOrEmpty(key) || link == null || !link.StartsWith("http://127.0.0.1:")) return;
        var host = new GameObject("ZLO Bridge") { hideFlags = HideFlags.DontSave };
        DontDestroyOnLoad(host);
        One = host.AddComponent<ZloBridge>();
        One.url = link; One.key = key;
    }

    void Start()
    {
        Application.runInBackground = true;
        Application.logMessageReceived += Logged;
        Say($"{{\"t\":\"hello\",\"engine\":\"unity\",\"name\":{Json.Str(Application.productName)},\"scene\":{Json.Str(SceneManager.GetActiveScene().name)},\"caps\":[\"pause\",\"step\",\"pick\",\"entities\",\"tune\",\"snapshot\",\"restore\",\"scene\"],\"w\":{Screen.width},\"h\":{Screen.height},\"schema\":\"unity\"}}");
        ZLO.ParamsChanged = true;
        StartCoroutine(Hear());
    }

    void OnDestroy() { Application.logMessageReceived -= Logged; if (One == this) One = null; }

    void Logged(string text, string trace, LogType type)
    {
        if (type == LogType.Log) return;
        ZLO.Event(type == LogType.Warning ? "console" : "error", text, type == LogType.Warning ? "warn" : "error");
    }

    internal void Say(string message) { queue.Add(message); if (queue.Count > 4000) queue.RemoveRange(0, 1000); }

    void FixedUpdate() { frame++; }

    void Update()
    {
        if (over) return;
        var now = Time.realtimeSinceStartup;
        costs.Add(Time.unscaledDeltaTime * 1000);
        for (var i = due.Count - 1; i >= 0; i--) if (due[i].at <= frame) { var does = due[i].does; due.RemoveAt(i); does(); }
        if (steps > 0 && --steps == 0) Hold(true);
        if (now - measured > 0.25f)
        {
            Say($"{{\"t\":\"perf\",\"at\":{Json.Num(At)},\"fps\":{Json.Num(costs.Count / Mathf.Max(now - measured, 0.001f))},\"ms\":[{string.Join(",", costs.Select(c => Json.Num(c)))}],\"entities\":{Entities().Count},\"memory_mb\":{Json.Num(UnityEngine.Profiling.Profiler.GetTotalAllocatedMemoryLong() / 1048576.0)}}}");
            costs.Clear(); measured = now;
            var name = SceneManager.GetActiveScene().name;
            if (name != scene) { scene = name; Say($"{{\"t\":\"scene\",\"name\":{Json.Str(name)}}}"); }
        }
        if (ZLO.ParamsChanged) { ZLO.ParamsChanged = false; Say($"{{\"t\":\"params\",\"list\":{ZLO.List()}}}"); }
        if (now - kept > 1 && Time.timeScale > 0) { kept = now; var snap = Snapshot(); if (snap != null) Say("{\"t\":\"snap\"," + snap.Substring(1)); }
        if (!sending && queue.Count > 0) StartCoroutine(Send());
        var every = now < streamUntil ? 1 / fps : 1;
        if (!filming && (shots.Count > 0 || now - filmed >= every)) { filmed = now; StartCoroutine(Picture(now < streamUntil || shots.Count > 0 ? wide : 480)); }
    }

    void Hold(bool on)
    {
        Time.timeScale = on ? 0 : speed;
        AudioListener.pause = on;
        Say($"{{\"t\":\"status\",\"paused\":{(on ? "true" : "false")},\"at\":{Json.Num(At)},\"frame\":{frame},\"speed\":{Json.Num(speed)}}}");
    }

    IEnumerator Send()
    {
        sending = true;
        var up = string.Join(",", queue); queue.Clear();
        using (var r = Post(url, Encoding.UTF8.GetBytes($"{{\"key\":{Json.Str(key)},\"up\":[{up}]}}"))) { yield return r.SendWebRequest(); if (r.responseCode == 410) over = true; }
        sending = false;
    }

    static UnityWebRequest Post(string to, byte[] body)
    {
        var r = new UnityWebRequest(to, "POST") { uploadHandler = new UploadHandlerRaw(body), downloadHandler = new DownloadHandlerBuffer(), timeout = 30 };
        r.SetRequestHeader("Content-Type", "text/plain");
        return r;
    }

    IEnumerator Hear()
    {
        while (!over)
        {
            using (var r = Post(url, Encoding.UTF8.GetBytes($"{{\"key\":{Json.Str(key)},\"wait_ms\":18000}}")))
            {
                yield return r.SendWebRequest();
                if (r.responseCode == 410) { over = true; yield break; }
                if (r.result != UnityWebRequest.Result.Success) { yield return new WaitForSecondsRealtime(1); continue; }
                if (Json.Read(r.downloadHandler.text) is Dictionary<string, object> said && said.TryGetValue("down", out var down) && down is List<object> all)
                    foreach (var d in all.OfType<Dictionary<string, object>>())
                    {
                        var id = d.TryGetValue("id", out var n) && n is double x ? (long)x : -1;
                        try { Obey(id, d["op"] as string, d.TryGetValue("args", out var a) ? a as Dictionary<string, object> ?? new Dictionary<string, object>() : new Dictionary<string, object>()); }
                        catch (Exception e) { Answer(id, null, e.Message); }
                    }
            }
        }
    }

    void Answer(long id, string value, string why = null)
    {
        if (id >= 0) Say($"{{\"t\":\"reply\",\"id\":{id},\"ok\":{(why == null ? "true" : "false")},\"value\":{value ?? "null"},\"error\":{Json.Str(why)}}}");
    }

    string Now() => $"{{\"paused\":{(Time.timeScale == 0 ? "true" : "false")},\"at\":{Json.Num(At)},\"frame\":{frame},\"speed\":{Json.Num(speed)},\"scene\":{Json.Str(SceneManager.GetActiveScene().name)}}}";

    static float F(Dictionary<string, object> a, string name, float or) => a.TryGetValue(name, out var v) && v is double d ? (float)d : or;

    void Obey(long id, string op, Dictionary<string, object> a)
    {
        switch (op)
        {
            case "pause": Hold(true); Answer(id, Now()); break;
            case "resume": Hold(false); Answer(id, Now()); break;
            case "step": steps = Mathf.Max(1, (int)F(a, "frames", 1)); Hold(false); due.Add((frame + steps, () => Answer(id, Now()))); break;
            case "speed": speed = F(a, "x", 1); if (Time.timeScale > 0) Time.timeScale = speed; Answer(id, Now()); break;
            case "restart": Hold(false); SceneManager.LoadScene(SceneManager.GetActiveScene().buildIndex); Answer(id, Now()); break;
            case "reload":
                // New scripts come with Unity's own domain reload; the scene is made anew and goes on where it was.
                var before = Snapshot();
                SceneManager.LoadScene(SceneManager.GetActiveScene().buildIndex);
                due.Add((frame + 3, () => { if (before != null) Load(((Dictionary<string, object>)Json.Read(before))["state"] as Dictionary<string, object>); }));
                Answer(id, Now()); break;
            case "scene": SceneManager.LoadScene((string)a["name"]); Answer(id, Now()); break;
            case "entities":
                var q = (a.TryGetValue("query", out var w) ? w as string ?? "" : "").ToLowerInvariant();
                var some = Entities().Where(e => q == "" || e.name.ToLowerInvariant().Contains(q) || e.GetType().Name.ToLowerInvariant().Contains(q)).ToList();
                Answer(id, $"{{\"count\":{some.Count},\"entities\":[{string.Join(",", some.Take((int)F(a, "limit", 100)).Select(Describe))}]}}"); break;
            case "inspect":
                var one = Entities().FirstOrDefault(e => e.GetInstanceID().ToString() == a["entity"] as string || e.name == a["entity"] as string);
                if (one == null) throw new Exception($"nothing is called {a["entity"]}");
                Answer(id, Describe(one)); break;
            case "pick":
                if (a.TryGetValue("region", out var g) && g is List<object> r && r.Count == 4)
                {
                    var rect = new Rect(Convert.ToSingle(r[0]), Convert.ToSingle(r[1]), Convert.ToSingle(r[2]), Convert.ToSingle(r[3]));
                    var got = Entities().Where(e => Box(e) is Rect b && b.Overlaps(rect));
                    Answer(id, $"{{\"kind\":\"region\",\"at\":{Json.Num(At)},\"entities\":[{string.Join(",", got.Select(Describe))}]}}"); break;
                }
                var p = new Vector2(F(a, "x", 0), F(a, "y", 0));
                var under = Entities().Where(e => Box(e) is Rect b && b.Contains(p)).OrderBy(e => { var b = Box(e).Value; return b.width * b.height; }).FirstOrDefault();
                Answer(id, under == null ? "null" : $"{{\"kind\":\"entity\",\"point\":[{Json.Num(p.x)},{Json.Num(p.y)}],\"at\":{Json.Num(At)},\"entities\":[{Describe(under)}]}}"); break;
            case "snapshot": var s = Snapshot(); Answer(id, s, s == null ? "no component keeps state: give one IZloState" : null); break;
            case "restore": case "replay":
                if (a.TryGetValue("state", out var st) && st is Dictionary<string, object> state && state.ContainsKey("game")) { Load(state); frame = (long)F(a, "frame", frame); }
                var last = (long)Mathf.Round(F(a, "until", (float)At) * 60 / 1000);
                Hold(false);
                due.Add((Math.Max(last, frame + 1), () => { Hold(true); Answer(id, op == "replay" ? Snapshot() ?? Now() : Now()); })); break;
            case "tune":
                if (a.TryGetValue("values", out var v) && v is Dictionary<string, object> values) foreach (var x in values) ZLO.Turn(x.Key, x.Value);
                if (a.TryGetValue("reset", out var z)) ZLO.Reset(z is List<object> names ? new HashSet<string>(names.OfType<string>()) : null);
                if (a.TryGetValue("settled", out var t) && t is List<object> done) ZLO.Settle(done.OfType<string>());
                Answer(id, ZLO.List()); break;
            case "shot": shots.Add(id); wide = 1280; break;
            case "stream": streamUntil = Time.realtimeSinceStartup + F(a, "for_ms", 7000) / 1000; fps = F(a, "fps", 30); wide = (int)F(a, "width", 1280); break;
            case "highlight": foreach (var e in Entities()) if (((List<object>)a["entities"]).Contains(e.GetInstanceID().ToString()) && Box(e) is Rect) Debug.DrawRay(e.transform.position, Vector3.up * 3, Color.yellow, 2); Answer(id, "true"); break;
            case "say": Debug.Log("ZLO: " + (a.TryGetValue("note", out var note) ? note : "")); break;
            default: throw new Exception($"this plugin does not know {op}");
        }
    }

    static List<MonoBehaviour> Entities()
    {
        var all = FindObjectsOfType<MonoBehaviour>().Where(b => !(b is ZloBridge)).ToList();
        var named = all.Where(b => b.GetType().GetCustomAttribute<ZloEntityAttribute>() != null).ToList();
        return (named.Count > 0 ? named : all.Where(b => b.GetComponentInChildren<Renderer>() && b.GetType().Assembly.GetName().Name.StartsWith("Assembly-CSharp"))).Take(800).ToList();
    }

    static Rect? Box(MonoBehaviour e)
    {
        var cam = Camera.main;
        if (e.transform is RectTransform rt)
        {
            var c = new Vector3[4]; rt.GetWorldCorners(c);
            return new Rect(c[0].x / Screen.width, 1 - c[1].y / Screen.height, (c[2].x - c[0].x) / Screen.width, (c[1].y - c[0].y) / Screen.height);
        }
        var renderer = e.GetComponentInChildren<Renderer>();
        if (!cam || !renderer) return null;
        var b = renderer.bounds; Vector2 lo = Vector2.one * 9, hi = Vector2.one * -9;
        for (var i = 0; i < 8; i++)
        {
            var v = cam.WorldToViewportPoint(b.center + Vector3.Scale(b.extents, new Vector3((i & 1) * 2 - 1, (i & 2) - 1, (i & 4) / 2 - 1)));
            if (v.z <= 0) return null;
            var q = new Vector2(v.x, 1 - v.y); lo = Vector2.Min(lo, q); hi = Vector2.Max(hi, q);
        }
        return Rect.MinMaxRect(lo.x, lo.y, hi.x, hi.y);
    }

    static string Describe(MonoBehaviour e)
    {
        var b = Box(e) ?? default;
        var state = new List<string> { $"\"position\":[{Json.Num(e.transform.position.x)},{Json.Num(e.transform.position.y)},{Json.Num(e.transform.position.z)}]" };
        foreach (var f in e.GetType().GetFields(BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic).Where(f => f.IsPublic || f.GetCustomAttribute<SerializeField>() != null).Take(60))
        {
            var v = f.GetValue(e);
            if (v is bool || v is int || v is float || v is string || v is Enum || v is Vector2 || v is Vector3) state.Add($"{Json.Str(f.Name)}:{(v is bool y ? y ? "true" : "false" : v is int || v is float ? Json.Num(Convert.ToDouble(v)) : Json.Str(v.ToString()))}");
        }
        var animator = e.GetComponentInChildren<Animator>();
        var clip = animator && animator.GetCurrentAnimatorClipInfoCount(0) > 0 ? animator.GetCurrentAnimatorClipInfo(0)[0].clip.name : null;
        return $"{{\"id\":\"{e.GetInstanceID()}\",\"type\":{Json.Str(e.GetType().Name)},\"name\":{Json.Str(e.name)},\"box\":[{Json.Num(b.x)},{Json.Num(b.y)},{Json.Num(b.width)},{Json.Num(b.height)}],\"animation\":{Json.Str(clip)},\"state\":{{{string.Join(",", state)}}}}}";
    }

    static string PathOf(Transform t) => t.parent ? PathOf(t.parent) + "/" + t.name + "#" + t.GetSiblingIndex() : t.name + "#" + t.GetSiblingIndex();

    string Snapshot()
    {
        var all = FindObjectsOfType<MonoBehaviour>().OfType<IZloState>().ToList();
        if (all.Count == 0) return null;
        var game = "{" + string.Join(",", all.Select(s => $"{Json.Str(PathOf(((MonoBehaviour)s).transform) + ":" + s.GetType().Name)}:{Json.Str(s.Save())}").OrderBy(x => x, StringComparer.Ordinal)) + "}";
        return $"{{\"at\":{Json.Num(At)},\"frame\":{frame},\"state\":{{\"game\":{game}}},\"hash\":\"{Animator.StringToHash(game)}\"}}";
    }

    static void Load(Dictionary<string, object> state)
    {
        if (state == null || !(state["game"] is Dictionary<string, object> game)) return;
        foreach (var s in FindObjectsOfType<MonoBehaviour>().OfType<IZloState>())
            if (game.TryGetValue(PathOf(((MonoBehaviour)s).transform) + ":" + s.GetType().Name, out var own)) s.Load(own as string);
    }

    IEnumerator Picture(int width)
    {
        filming = true;
        yield return new WaitForEndOfFrame();
        var whole = ScreenCapture.CaptureScreenshotAsTexture();
        var w = Mathf.Min(width, whole.width); var h = Mathf.Max(1, whole.height * w / whole.width);
        var small = RenderTexture.GetTemporary(w, h); Graphics.Blit(whole, small);
        var was = RenderTexture.active; RenderTexture.active = small;
        var read = new Texture2D(w, h, TextureFormat.RGB24, false); read.ReadPixels(new Rect(0, 0, w, h), 0, 0); read.Apply();
        RenderTexture.active = was; RenderTexture.ReleaseTemporary(small);
        var body = Encoding.UTF8.GetBytes($"{{\"key\":{Json.Str(key)},\"w\":{w},\"h\":{h}}}\n").Concat(read.EncodeToJPG(78)).ToArray();
        Destroy(whole); Destroy(read);
        using (var r = Post(url + "/frame", body)) yield return r.SendWebRequest();
        foreach (var id in shots) Answer(id, "true");
        shots.Clear(); filming = false;
    }
}

/// The little JSON the link needs, so the bridge depends on no package.
static class Json
{
    public static string Num(double v) => double.IsNaN(v) || double.IsInfinity(v) ? "null" : Math.Round(v, 4).ToString(CultureInfo.InvariantCulture);
    public static string Str(string s)
    {
        if (s == null) return "null";
        var b = new StringBuilder("\"");
        foreach (var c in s) { if (c == '"' || c == '\\') b.Append('\\').Append(c); else if (c < ' ') b.Append("\\u").Append(((int)c).ToString("x4")); else b.Append(c); }
        return b.Append('"').ToString();
    }
    public static object Read(string s) { var i = 0; try { return Value(s, ref i); } catch (Exception e) when (e is IndexOutOfRangeException || e is FormatException) { return null; } }
    static void Space(string s, ref int i) { while (char.IsWhiteSpace(s[i])) i++; }
    static object Value(string s, ref int i)
    {
        Space(s, ref i);
        switch (s[i])
        {
            case '{':
                var map = new Dictionary<string, object>(); i++; Space(s, ref i);
                while (s[i] != '}') { Space(s, ref i); var k = Text(s, ref i); Space(s, ref i); i++; map[k] = Value(s, ref i); Space(s, ref i); if (s[i] == ',') i++; Space(s, ref i); }
                i++; return map;
            case '[':
                var list = new List<object>(); i++; Space(s, ref i);
                while (s[i] != ']') { list.Add(Value(s, ref i)); Space(s, ref i); if (s[i] == ',') i++; Space(s, ref i); }
                i++; return list;
            case '"': return Text(s, ref i);
            case 't': i += 4; return true;
            case 'f': i += 5; return false;
            case 'n': i += 4; return null;
        }
        var from = i; while (i < s.Length && "+-0123456789.eE".IndexOf(s[i]) >= 0) i++;
        return double.Parse(s.Substring(from, i - from), CultureInfo.InvariantCulture);
    }
    static string Text(string s, ref int i)
    {
        var b = new StringBuilder(); i++;
        while (s[i] != '"')
        {
            if (s[i] != '\\') { b.Append(s[i++]); continue; }
            i++;
            switch (s[i]) { case 'n': b.Append('\n'); break; case 't': b.Append('\t'); break; case 'r': b.Append('\r'); break; case 'b': b.Append('\b'); break; case 'f': b.Append('\f'); break; case 'u': b.Append((char)Convert.ToInt32(s.Substring(i + 1, 4), 16)); i += 4; break; default: b.Append(s[i]); break; }
            i++;
        }
        i++; return b.ToString();
    }
}
