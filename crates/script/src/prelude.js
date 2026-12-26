// EffectCraft scripting: an After Effects-style object model over the engine.
//
// Written from the behaviour the After Effects Scripting Guide documents (object names,
// attributes, methods). Reads go through `__query(kind, json)`; every edit runs an engine command
// through `__exec(id, json)`, so it is undoable and identical to the UI's action.

var __ecGlobal = this;

// The scripting host keeps wrappers stable for each project item and comp/layer id.
// Clear them when loading a different document, whose IDs may be reused.
var __itemCache = Object.create(null), __layerCache = Object.create(null);
function __clearIdentityCache() {
  __itemCache = Object.create(null);
  __layerCache = Object.create(null);
}
function __call(id, p) {
  var r = __exec(id, JSON.stringify(p || {}));
  if (id === "file.newProject" || id === "file.open" || id === "file.revert") __clearIdentityCache();
  return r === undefined || r === "" ? null : JSON.parse(r);
}
function __get(kind, a) {
  return JSON.parse(__query(kind, JSON.stringify(a || {})));
}
function __err(msg) {
  return new Error(msg);
}
function __num(v, what) {
  var n = Number(v);
  if (typeof v === "boolean" || Number.isNaN(n)) throw __err((what || "value") + " must be a number");
  return n;
}
function __str(v) {
  if (v === undefined || v === null) return "";
  if (v instanceof File || v instanceof Folder) return v.fsName;
  return String(v);
}

// ExtendScript includes the ES3 String.substr(start, length) method, which Boa
// does not currently provide. Follow its legacy length (not end-index) semantics.
if (typeof String.prototype.substr !== "function") {
  Object.defineProperty(String.prototype, "substr", {
    value: function (start, length) {
      if (this === null || this === undefined) throw new TypeError("String.substr called on null or undefined");
      var text = String(this), n = text.length;
      var from = Number(start);
      if (Number.isNaN(from)) from = 0;
      // ToIntegerOrInfinity, then clamp positive or negative offsets.
      from = from < 0 ? Math.max(n + Math.ceil(from), 0) : Math.min(Math.floor(from), n);
      var count = length === undefined ? n - from : Number(length);
      if (Number.isNaN(count) || count <= 0) return "";
      return text.slice(from, from + count);
    },
    writable: true, configurable: true
  });
}

// ------------------------------------------------------------------ enums

function __enum(name, keys, base) {
  var e = {};
  for (var i = 0; i < keys.length; i++) e[keys[i]] = base + i;
  e.__name = name;
  e.__keys = keys;
  e.__base = base;
  return e;
}
function __enumKey(e, v) {
  var i = v - e.__base;
  return i >= 0 && i < e.__keys.length ? e.__keys[i] : null;
}

var BlendingMode = __enum("BlendingMode", [
  "NORMAL", "DISSOLVE", "DANCING_DISSOLVE", "DARKEN", "MULTIPLY", "COLOR_BURN", "CLASSIC_COLOR_BURN", "LINEAR_BURN",
  "DARKER_COLOR", "ADD", "LIGHTEN", "SCREEN", "COLOR_DODGE", "CLASSIC_COLOR_DODGE", "LINEAR_DODGE", "LIGHTER_COLOR",
  "OVERLAY", "SOFT_LIGHT", "HARD_LIGHT", "LINEAR_LIGHT", "VIVID_LIGHT", "PIN_LIGHT", "HARD_MIX", "DIFFERENCE",
  "CLASSIC_DIFFERENCE", "EXCLUSION", "SUBTRACT", "DIVIDE", "HUE", "SATURATION", "COLOR", "LUMINOSITY", "STENCIL_ALPHA",
  "STENCIL_LUMA", "SILHOUETE_ALPHA", "SILHOUETTE_LUMA", "ALPHA_ADD", "LUMINESCENT_PREMUL"], 5212);
BlendingMode.SILHOUETTE_ALPHA = BlendingMode.SILHOUETE_ALPHA;
var KeyframeInterpolationType = __enum("KeyframeInterpolationType", ["LINEAR", "BEZIER", "HOLD"], 6612);
var TrackMatteType = __enum("TrackMatteType", ["NO_TRACK_MATTE", "ALPHA", "ALPHA_INVERTED", "LUMA", "LUMA_INVERTED"], 5012);
var LightType = __enum("LightType", ["PARALLEL", "SPOT", "POINT", "AMBIENT", "ENVIRONMENT"], 4412);
// In After Effects' order and numbers (26.3): right comes before centre.
var ParagraphJustification = __enum("ParagraphJustification", [
  "MULTIPLE_JUSTIFICATIONS", "LEFT_JUSTIFY", "RIGHT_JUSTIFY", "CENTER_JUSTIFY", "FULL_JUSTIFY_LASTLINE_LEFT",
  "FULL_JUSTIFY_LASTLINE_RIGHT", "FULL_JUSTIFY_LASTLINE_CENTER", "FULL_JUSTIFY_LASTLINE_FULL"], 7412);
var PropertyValueType = __enum("PropertyValueType", [
  "NO_VALUE", "ThreeD_SPATIAL", "ThreeD", "TwoD_SPATIAL", "TwoD", "OneD", "COLOR", "CUSTOM_VALUE", "MARKER",
  "LAYER_INDEX", "MASK_INDEX", "SHAPE", "TEXT_DOCUMENT"], 6412);
var PropertyType = __enum("PropertyType", ["PROPERTY", "INDEXED_GROUP", "NAMED_GROUP"], 6212);
// TextDocument.autoKernType (numbers as After Effects 26.3 gives them).
var AutoKernType = __enum("AutoKernType", ["NO_AUTO_KERN", "METRIC_KERN", "OPTICAL_KERN"], 11412);
var LayerQuality = __enum("LayerQuality", ["BEST", "DRAFT", "WIREFRAME"], 4612);
var LayerSamplingQuality = __enum("LayerSamplingQuality", ["BILINEAR", "BICUBIC"], 4812);
var FrameBlendingType = __enum("FrameBlendingType", ["NO_FRAME_BLEND", "FRAME_MIX", "PIXEL_MOTION"], 4012);
var AutoOrientType = __enum("AutoOrientType", ["NO_AUTO_ORIENT", "ALONG_PATH", "CAMERA_OR_POINT_OF_INTEREST", "CHARACTERS_TOWARD_CAMERA"], 4212);
var MaskMode = __enum("MaskMode", ["NONE", "ADD", "SUBTRACT", "INTERSECT", "LIGHTEN", "DARKEN", "DIFFERENCE"], 6812);
var RQItemStatus = __enum("RQItemStatus", ["WILL_CONTINUE", "NEEDS_OUTPUT", "UNQUEUED", "QUEUED", "RENDERING", "USER_STOPPED", "ERR_STOPPED", "DONE"], 3012);
var CloseOptions = __enum("CloseOptions", ["DO_NOT_SAVE_CHANGES", "PROMPT_TO_SAVE_CHANGES", "SAVE_CHANGES"], 1212);
var ImportAsType = __enum("ImportAsType", ["COMP_CROPPED_LAYERS", "FOOTAGE", "COMP", "PROJECT"], 3812);
// Accept the longer names used by some ExtendScript hosts.
ImportAsType.COMPOSITION_CROPPED_LAYERS = ImportAsType.COMP_CROPPED_LAYERS;
ImportAsType.COMPOSITION = ImportAsType.COMP;
var TimeDisplayType = __enum("TimeDisplayType", ["FRAMES", "TIMECODE"], 2012);
// After Effects' values (FC_START_0 = 2612), as in docsforadobe/Types-for-Adobe.
var FramesCountType = __enum("FramesCountType", ["FC_START_0", "FC_START_1", "FC_TIMECODE_CONVERSION"], 2612);
var LogType = __enum("LogType", ["ERRORS_ONLY", "ERRORS_AND_SETTINGS", "ERRORS_AND_PER_FRAME_INFO"], 3212);
var KeyframeLabel = __enum("KeyframeLabel", ["NONE"], 0);

var __blendNames = {};
(function () {
  var labels = ["Normal", "Dissolve", "Dancing Dissolve", "Darken", "Multiply", "Color Burn", "Classic Color Burn",
    "Linear Burn", "Darker Color", "Add", "Lighten", "Screen", "Color Dodge", "Classic Color Dodge", "Linear Dodge",
    "Lighter Color", "Overlay", "Soft Light", "Hard Light", "Linear Light", "Vivid Light", "Pin Light", "Hard Mix",
    "Difference", "Classic Difference", "Exclusion", "Subtract", "Divide", "Hue", "Saturation", "Color", "Luminosity",
    "Stencil Alpha", "Stencil Luma", "Silhouette Alpha", "Silhouette Luma", "Alpha Add", "Luminescent Premul"];
  for (var i = 0; i < labels.length; i++) __blendNames[labels[i]] = BlendingMode.__base + i;
})();
function __blendLabel(v) {
  for (var k in __blendNames) if (__blendNames[k] === v) return k;
  throw __err("Bad blendingMode value " + v);
}

var __interpKey = { 6612: "linear", 6613: "bezier", 6614: "hold" };
var __matteKind = { 5013: "alpha", 5014: "alphaInverted", 5015: "luma", 5016: "lumaInverted" };
var __matteEnum = { Alpha: 5013, AlphaInverted: 5014, Luma: 5015, LumaInverted: 5016 };
var __justKey = {};
__justKey[ParagraphJustification.LEFT_JUSTIFY] = "left";
__justKey[ParagraphJustification.CENTER_JUSTIFY] = "center";
__justKey[ParagraphJustification.RIGHT_JUSTIFY] = "right";
__justKey[ParagraphJustification.FULL_JUSTIFY_LASTLINE_LEFT] = "justifyLeft";
__justKey[ParagraphJustification.FULL_JUSTIFY_LASTLINE_CENTER] = "justifyCenter";
__justKey[ParagraphJustification.FULL_JUSTIFY_LASTLINE_RIGHT] = "justifyRight";
__justKey[ParagraphJustification.FULL_JUSTIFY_LASTLINE_FULL] = "justifyAll";

// ------------------------------------------------------------------ output, $ and dialogs

function writeLn(s) { __print(__str(s)); }
function write(s) { __print(__str(s)); }
function alert(s) { __print(__str(s)); }
function confirm(s) { __print(__str(s)); return true; }
function prompt(msg, def) { __print(__str(msg)); return def === undefined ? "" : def; }
function clearOutput() {}

var $ = {
  writeln: function () { __print(Array.prototype.slice.call(arguments).map(__str).join("")); },
  write: function () { __print(Array.prototype.slice.call(arguments).map(__str).join("")); },
  sleep: function () {},
  gc: function () {},
  global: __ecGlobal,
  level: 0,
  engineName: "boa",
  get fileName() { return __get("app").scriptName; },
  get os() { return "EffectCraft"; },
  get version() { return "EffectCraft scripting"; },
  get locale() { return "en_US"; },
  // Evaluates the file in the global scope and returns its last value (`timeout` is ignored).
  evalFile: function (file, timeout) { return __evalFile(__str(file)); },
};

// ------------------------------------------------------------------ BridgeTalk

// Which application a script runs in, for scripts and frameworks that ask during initialisation.
// EffectCraft names itself rather than posing as another application; messages to other
// applications aren't supported.
function BridgeTalk() {
  if (!(this instanceof BridgeTalk)) return new BridgeTalk();
  this.target = "";
  this.sender = BridgeTalk.appSpecifier;
  this.body = "";
  this.type = "ExtendScript";
  this.headers = {};
  this.timeout = 0;
  this.onResult = null;
  this.onError = null;
  this.onReceived = null;
  this.onTimeout = null;
}
BridgeTalk.prototype.send = function () {
  throw __err("BridgeTalk: sending messages to other applications is not supported in EffectCraft");
};
BridgeTalk.prototype.sendResult = BridgeTalk.prototype.send;
BridgeTalk.prototype.toString = function () { return "[object BridgeTalk]"; };
BridgeTalk.appName = "effectcraft";
Object.defineProperty(BridgeTalk, "appVersion", { get: function () { return __get("app").buildName; } });
Object.defineProperty(BridgeTalk, "appSpecifier", { get: function () { return "effectcraft-" + BridgeTalk.appVersion; } });
BridgeTalk.appLocale = "en_US";
BridgeTalk.appInstance = "";
BridgeTalk.appStatus = "idle";
BridgeTalk.onReceive = null;
BridgeTalk.__isSelf = function (spec) { return String(spec === undefined || spec === null ? "" : spec).split("-")[0].toLowerCase() === "effectcraft"; };
BridgeTalk.isRunning = function (spec) { return BridgeTalk.__isSelf(spec); };
BridgeTalk.launch = function (spec) { return BridgeTalk.__isSelf(spec); };
BridgeTalk.getSpecifier = function (name) { return BridgeTalk.__isSelf(name) ? BridgeTalk.appSpecifier : null; };
BridgeTalk.getDisplayName = function (spec) { return BridgeTalk.__isSelf(spec) ? "EffectCraft" : null; };
BridgeTalk.getTargets = function () { return [BridgeTalk.appName]; };
BridgeTalk.getStatus = function (spec) { return spec === undefined || BridgeTalk.__isSelf(spec) ? "IDLE" : "ISNOTINSTALLED"; };
BridgeTalk.bringToFront = function () {};
BridgeTalk.pump = function () { return false; };

// ------------------------------------------------------------------ File / Folder

function __trimPathSeparators(path) {
  var end = path.length;
  while (end > 0 && (path.charAt(end - 1) === "/" || path.charAt(end - 1) === "\\")) end--;
  return path.slice(0, end);
}
function __join(a, b) { return __trimPathSeparators(a) + "/" + b; }

function File(path) {
  if (!(this instanceof File)) return new File(path);
  this.__path = path === undefined ? "" : __str(path);
  this.__buf = null;
  this.__mode = null;
  this.__pos = 0;
  this.encoding = "UTF-8";
  this.lineFeed = "Unix";
  this.error = "";
}
File.prototype = {
  constructor: File,
  get fsName() { return this.__path; },
  get fullName() { return this.__path; },
  get absoluteURI() { return this.__path; },
  get name() { return this.__path.split(/[\/\\]/).pop(); },
  get displayName() { return this.name; },
  get path() { var p = this.__path.split(/[\/\\]/); p.pop(); return p.join("/"); },
  get parent() { return new Folder(this.path); },
  get exists() { return JSON.parse(__file("exists", this.__path)) === true; },
  get length() { return this.__buf !== null ? this.__buf.length : (this.exists ? JSON.parse(__file(this.encoding.toUpperCase() === "BINARY" ? "readBinary" : "read", this.__path)).length : 0); },
  get eof() { return this.__buf === null || this.__pos >= this.__buf.length; },
  toString: function () { return this.__path; },
  open: function (mode) {
    mode = (mode || "r").charAt(0).toLowerCase();
    this.__mode = mode;
    this.__pos = 0;
    if (mode === "r" || mode === "e") {
      // Throws when the location is off limits (the scripting file gate).
      if (!JSON.parse(__file("access", this.__path))) {
        if (mode === "r") { this.error = "File not found"; return false; }
        this.__buf = "";
        return true;
      }
      this.__buf = JSON.parse(__file(this.encoding.toUpperCase() === "BINARY" ? "readBinary" : "read", this.__path));
    } else if (mode === "a") {
      this.__buf = this.exists ? JSON.parse(__file(this.encoding.toUpperCase() === "BINARY" ? "readBinary" : "read", this.__path)) : "";
      this.__pos = this.__buf.length;
    } else {
      // Check the gate now, like After Effects refusing to open a file for writing.
      JSON.parse(__file("write", this.__path, ""));
      this.__buf = "";
    }
    return true;
  },
  read: function (n) {
    if (this.__buf === null) this.open("r");
    if (this.__buf === null) return "";
    var s = n === undefined ? this.__buf.substring(this.__pos) : this.__buf.substring(this.__pos, this.__pos + n);
    this.__pos += s.length;
    return s;
  },
  readln: function () {
    if (this.__buf === null) this.open("r");
    if (this.__buf === null) return "";
    var i = this.__buf.indexOf("\n", this.__pos);
    var end = i < 0 ? this.__buf.length : i;
    var s = this.__buf.substring(this.__pos, end).replace(/\r$/, "");
    this.__pos = i < 0 ? this.__buf.length : i + 1;
    return s;
  },
  write: function () {
    if (this.__mode !== "w" && this.__mode !== "a" && this.__mode !== "e") throw __err("File is not open for writing");
    var s = Array.prototype.slice.call(arguments).map(__str).join("");
    this.__buf = this.__buf.substring(0, this.__pos) + s + this.__buf.substring(this.__pos + s.length);
    this.__pos += s.length;
    return true;
  },
  writeln: function () { return this.write(Array.prototype.slice.call(arguments).map(__str).join("") + "\n"); },
  seek: function (p) { this.__pos = p; return true; },
  tell: function () { return this.__pos; },
  close: function () {
    if ((this.__mode === "w" || this.__mode === "a" || this.__mode === "e") && this.__buf !== null) {
      __file(this.encoding.toUpperCase() === "BINARY" ? "writeBinary" : "write", this.__path, this.__buf);
    }
    this.__buf = null;
    this.__mode = null;
    return true;
  },
  remove: function () { return JSON.parse(__file("remove", this.__path)); },
  copy: function (to) { return JSON.parse(__file("copy", this.__path, __str(to))); },
  rename: function () { throw __err("File.rename is not supported"); },
  execute: function () { return JSON.parse(__file("execute", this.__path)); },
  openDlg: function (prompt, filter, multiSelect) { return __pickFile("open", prompt, filter, multiSelect, this.__path); },
  saveDlg: function (prompt, filter) { return __pickFile("save", prompt, filter, false, this.__path); },
};
// The app's file dialog (#2778): a File (an array of them with multiSelect), a Folder for
// "folder", or null when cancelled, and where no dialog can be shown (the Script Console, the
// web, headless runs). Filters are strings ("*.jsx", "Audio:*.mp3;*.wav"); a function (macOS)
// offers every file.
function __pickFile(kind, prompt, filter, multiSelect, start) {
  var opt = function (v) { return v === undefined || v === null ? null : __str(v); };
  var r = JSON.parse(__fileDialog(kind, opt(prompt), typeof filter === "string" ? filter : null, !!multiSelect, opt(start)));
  if (!r || !r.length) return null;
  if (kind === "folder") return new Folder(r[0]);
  if (kind === "open" && multiSelect) return r.map(function (p) { return new File(p); });
  return new File(r[0]);
}
File.openDialog = function (prompt, filter, multiSelect) { return __pickFile("open", prompt, filter, multiSelect); };
File.saveDialog = function (prompt, filter) { return __pickFile("save", prompt, filter, false); };
File.decode = function (s) { return decodeURIComponent(s); };
File.encode = function (s) { return encodeURIComponent(s); };
File.fs = "EffectCraft";

function Folder(path) {
  if (!(this instanceof Folder)) return new Folder(path);
  this.__path = path === undefined ? "" : __str(path);
}

// ECMAScript's legacy case canonicalisation (what a `/i` regular expression compares with): the
// upper case form when it is one code unit, and not an ASCII letter for a non-ASCII one.
function __canon(ch) {
  var u = ch.toUpperCase();
  if (u.length !== 1) return ch;
  if (ch.charCodeAt(0) >= 128 && u.charCodeAt(0) < 128) return ch;
  return u;
}

// A case-insensitive `*` / `?` file mask match in time bounded by mask × name length (a
// regular expression of `.*` runs backtracks combinatorially on overlapping wildcards).
function __globMatch(mask, name) {
  // Wildcards run over the original name (lowercasing it can change its length: "İ" becomes
  // two code units); literal characters compare one at a time, case-insensitively as `/i` does
  // ("ς" and "σ" and "Σ" match each other).
  var p = mask, s = name;
  var i = 0, j = 0, star = -1, mark = 0;
  while (j < s.length) {
    if (i < p.length && (p[i] === "?" || p[i] === s[j] || __canon(p[i]) === __canon(s[j]))) { i++; j++; }
    else if (i < p.length && p[i] === "*") { star = i++; mark = j; }
    else if (star !== -1) { i = star + 1; j = ++mark; }
    else return false;
  }
  while (i < p.length && p[i] === "*") i++;
  return i === p.length;
}

Folder.prototype = {
  constructor: Folder,
  get fsName() { return this.__path; },
  get fullName() { return this.__path; },
  get absoluteURI() { return this.__path; },
  get name() { return __trimPathSeparators(this.__path).split(/[\/\\]/).pop(); },
  get displayName() { return this.name; },
  get path() { var p = __trimPathSeparators(this.__path).split(/[\/\\]/); p.pop(); return p.join("/"); },
  get parent() { return new Folder(this.path); },
  get exists() { return JSON.parse(__file("isDir", this.__path)) === true; },
  toString: function () { return this.__path; },
  create: function () { return JSON.parse(__file("mkdir", this.__path)); },
  remove: function () { return JSON.parse(__file("remove", this.__path)); },
  getFiles: function (mask) {
    var names = JSON.parse(__file("list", this.__path));
    var out = [];
    for (var i = 0; i < names.length; i++) {
      var n = names[i];
      if (typeof mask === "string" && mask !== "*" && !__globMatch(mask, n.split(/[\/\\]/).pop())) continue;
      var isDir = JSON.parse(__file("isDir", n));
      var f = isDir ? new Folder(n) : new File(n);
      if (typeof mask === "function" && !mask(f)) continue;
      out.push(f);
    }
    return out;
  },
  selectDlg: function (prompt) { return __pickFile("folder", prompt, null, false, this.__path); },
};
Folder.selectDialog = function (prompt) { return __pickFile("folder", prompt, null, false); };
Object.defineProperty(Folder, "current", { get: function () { var d = __get("app").projectDir; return d ? new Folder(d) : null; } });
Object.defineProperty(Folder, "temp", { get: function () { return null; } });
Object.defineProperty(Folder, "desktop", { get: function () { return null; } });
Object.defineProperty(Folder, "myDocuments", { get: function () { return null; } });

// TCP sockets (behind Allow Scripts to Write Files and Access Network; see socket.rs).
function Socket() {
  if (!(this instanceof Socket)) return new Socket();
  __sock("check", 0, "{}");
  this.__id = 0;
  this.host = "";
  this.timeout = 10;
  this.encoding = "ASCII";
  this.error = "";
}
function __sockCall(s, op, extra) {
  var p = extra || {};
  p.timeout = s.timeout;
  p.encoding = s.encoding;
  var r = JSON.parse(__sock(op, s.__id, JSON.stringify(p)));
  s.error = r.error || "";
  return r;
}
Socket.prototype = {
  constructor: Socket,
  get connected() { return this.__id > 0 && __sockCall(this, "connected").value === true; },
  get eof() { return this.__id === 0 || __sockCall(this, "eof").value === true; },
  open: function (host, encoding) {
    if (this.__id) this.close();
    if (encoding) this.encoding = String(encoding);
    var r = __sockCall(this, "open", { host: String(host) });
    if (r.error) return false;
    this.__id = r.id;
    this.host = String(host);
    return true;
  },
  listen: function (port, encoding) {
    if (this.__id) this.close();
    if (encoding) this.encoding = String(encoding);
    var r = __sockCall(this, "listen", { port: __num(port, "port") });
    if (r.error) return false;
    this.__id = r.id;
    this.host = "127.0.0.1:" + r.port;
    this.port = r.port;
    return true;
  },
  poll: function () {
    if (!this.__id) return null;
    var r = __sockCall(this, "poll");
    if (r.id === null || r.id === undefined) return null;
    var s = Object.create(Socket.prototype);
    s.__id = r.id;
    s.host = r.host || "";
    s.timeout = this.timeout;
    s.encoding = this.encoding;
    s.error = "";
    return s;
  },
  read: function (count) {
    if (!this.__id) return "";
    return __sockCall(this, "read", { count: count === undefined ? -1 : __num(count, "count") }).data || "";
  },
  readln: function () { return this.__id ? __sockCall(this, "readln").data || "" : ""; },
  write: function () {
    if (!this.__id) return false;
    var s = Array.prototype.slice.call(arguments).map(__str).join("");
    return !__sockCall(this, "write", { data: s }).error;
  },
  writeln: function () { return this.write(Array.prototype.slice.call(arguments).map(__str).join("") + "\n"); },
  close: function () {
    if (this.__id) __sockCall(this, "close");
    this.__id = 0;
    return true;
  },
  toString: function () { return "[object Socket]"; }
};
var system = { callSystem: function () { throw __err("scripts can't run system commands"); } };

// ------------------------------------------------------------------ helpers

// Unknown attributes of property groups and layers resolve to child properties, like After
// Effects (`layer.transform.position`, `layer.Effects`, `effect.blurriness`).
var __attr = {
  get: function (t, k, r) {
    if (typeof k !== "string" || k in t || k.charAt(0) === "_" || k === "toJSON" || k === "then") return Reflect.get(t, k, r);
    // `r`, not `t`: the child keeps the callable layer, so its `parentProperty` can be called too.
    var c = r.property(k);
    return c === null ? undefined : c;
  },
};

// Layers, property groups and properties are callable, like After Effects: `layer("Effects")`,
// `fx(1)` and `effect("Slider Control")("Slider")` are `.property(...)`. A Proxy is callable
// only around a function, so the object's state moves onto an arrow function (no `prototype`;
// its own `name` and `length` are removed so the object's getters show) with the object's
// prototype; `instanceof` and attribute access are unchanged.
function __callable(o) {
  var f = () => undefined;
  delete f.name;
  delete f.length;
  Object.setPrototypeOf(f, Object.getPrototypeOf(o));
  var keys = Object.keys(o);
  for (const elem of keys) f[elem] = o[elem];
  var self = new Proxy(f, {
    get: __attr.get,
    apply: function (t, thisArg, args) { return self.property(args[0]); },
  });
  return self;
}

// 1-based collections with `[n]` access.
var __coll = {
  get: function (t, k, r) {
    if (typeof k === "string" && /^[0-9]+$/.test(k)) return t.__at(Number.parseInt(k, 10));
    return Reflect.get(t, k, r);
  },
};

function KeyframeEase(speed, influence) {
  if (!(this instanceof KeyframeEase)) return new KeyframeEase(speed, influence);
  this.speed = speed === undefined ? 0 : speed;
  this.influence = influence === undefined ? 16.666666667 : influence;
}

function Shape() {
  if (!(this instanceof Shape)) return new Shape();
  for (const k of ["vertices", "inTangents", "outTangents"]) __shapeList(this, k);
  this.closed = true;
  for (const k of ["featherSegLocs", "featherRelSegLocs", "featherRadii", "featherInterps", "featherTensions", "featherTypes", "featherRelCornerAngles"]) __shapeList(this, k);
}
// A shape's lists are copied in and out, so two shapes never share points (scripts reuse one array for many keys).
function __shapeList(shape, k) {
  var list = [], copy = function (v) { return v instanceof Array ? v.map(function (e) { return e instanceof Array ? e.slice() : e; }) : v; };
  Object.defineProperty(shape, k, { enumerable: true, configurable: true, get: function () { return copy(list); }, set: function (v) { list = copy(v); } });
}

function MarkerValue(comment, chapter, url, frameTarget, cuePointName, params) {
  if (!(this instanceof MarkerValue)) return new MarkerValue(comment, chapter, url, frameTarget, cuePointName, params);
  this.comment = comment === undefined ? "" : String(comment);
  this.chapter = chapter === undefined ? "" : String(chapter);
  this.url = url === undefined ? "" : String(url);
  this.frameTarget = frameTarget === undefined ? "" : String(frameTarget);
  this.cuePointName = cuePointName === undefined ? "" : String(cuePointName);
  this.duration = 0;
  this.eventCuePoint = false;
  this.label = 0;
  this.protectedRegion = false;
  this.__params = [];
  if (params) this.setParameters(params);
}
MarkerValue.prototype.getParameters = function () {
  var o = {};
  for (const elem of this.__params) o[elem[0]] = elem[1];
  return o;
};
MarkerValue.prototype.setParameters = function (o) {
  this.__params = [];
  for (var k in o) this.__params.push([k, String(o[k])]);
};

// ------------------------------------------------------------------ TextDocument

// `layer.setText` keys of each TextDocument attribute.
var __textKeys = {
  font: "font", fontStyle: "style", fontSize: "size", fillColor: "fill", strokeColor: "stroke", strokeWidth: "strokeWidth",
  applyFill: "applyFill", applyStroke: "applyStroke", strokeOverFill: "strokeOverFill", tracking: "tracking",
  baselineShift: "baselineShift", horizontalScale: "hScale", verticalScale: "vScale", fauxBold: "fauxBold",
  fauxItalic: "fauxItalic", allCaps: "allCaps", smallCaps: "smallCaps", tsume: "tsume", superscript: "superscript",
  subscript: "subscript", ligature: "ligatures", startIndent: "indentLeft", endIndent: "indentRight",
  firstLineIndent: "indentFirst", spaceBefore: "spaceBefore", spaceAfter: "spaceAfter",
};

function TextDocument(text) {
  if (!(this instanceof TextDocument)) return new TextDocument(text);
  this.__base = null;
  this.__changed = {};
  this.__text = text === undefined ? "" : String(text);
  this.__textSet = text !== undefined;
}
TextDocument.__from = function (doc) {
  var t = new TextDocument();
  t.__base = doc;
  t.__text = doc.text;
  t.__textSet = false;
  return t;
};
TextDocument.prototype = {
  constructor: TextDocument,
  get text() { return this.__text; },
  set text(v) { this.__text = String(v); this.__textSet = true; },
  __style: function (k, d) {
    if (k in this.__changed) return this.__changed[k];
    if (this.__base?.first && k in this.__base.first) return this.__base.first[k];
    if (this.__base?.para && k in this.__base.para) return this.__base.para[k];
    return d;
  },
  __set: function (k, v) { this.__changed[k] = v; },
  get font() { return this.__style("font", "Inter"); },
  set font(v) { this.__set("font", String(v)); },
  get fontFamily() { return this.font; },
  get fontStyle() { return this.__style("style", "Regular"); },
  set fontStyle(v) { this.__set("style", String(v)); },
  get fontSize() { return this.__style("size", 72); },
  set fontSize(v) { this.__set("size", __num(v, "fontSize")); },
  get fillColor() { var c = this.__style("fill", [1, 1, 1, 1]); return [c[0], c[1], c[2]]; },
  set fillColor(v) { this.__set("fill", [v[0], v[1], v[2], v.length > 3 ? v[3] : 1]); },
  get strokeColor() { var c = this.__style("stroke", [0, 0, 0, 1]); return [c[0], c[1], c[2]]; },
  set strokeColor(v) { this.__set("stroke", [v[0], v[1], v[2], v.length > 3 ? v[3] : 1]); },
  get strokeWidth() { return this.__style("strokeWidth", 0); },
  set strokeWidth(v) { this.__set("strokeWidth", __num(v, "strokeWidth")); },
  get applyFill() { return this.__style("applyFill", true); },
  set applyFill(v) { this.__set("applyFill", !!v); },
  get applyStroke() { return this.__style("applyStroke", false); },
  set applyStroke(v) { this.__set("applyStroke", !!v); },
  get strokeOverFill() { return "strokeOverFill" in this.__changed ? this.__changed.strokeOverFill : (this.__base ? this.__base.stroke_over_fill : true); },
  set strokeOverFill(v) { this.__set("strokeOverFill", !!v); },
  get tracking() { return this.__style("tracking", 0); },
  set tracking(v) { this.__set("tracking", __num(v, "tracking")); },
  get leading() { var l = this.__style("leading", "auto"); return l === "auto" ? this.fontSize * 1.2 : l; },
  set leading(v) { this.__set("leading", __num(v, "leading")); },
  get autoLeading() { return this.__style("leading", "auto") === "auto"; },
  set autoLeading(v) { if (v) this.__set("leading", "auto"); },
  get justification() {
    var j = this.__style("justify", "left");
    for (var k in __justKey) if (__justKey[k] === j) return Number(k);
    return ParagraphJustification.LEFT_JUSTIFY;
  },
  set justification(v) {
    var k = __justKey[v];
    if (!k) throw __err("Bad justification value " + v);
    this.__set("justify", k);
  },
  get baselineShift() { return this.__style("baselineShift", 0); },
  set baselineShift(v) { this.__set("baselineShift", __num(v)); },
  get horizontalScale() { return this.__style("hScale", 100) / 100; },
  set horizontalScale(v) { this.__set("hScale", __num(v) * 100); },
  get verticalScale() { return this.__style("vScale", 100) / 100; },
  set verticalScale(v) { this.__set("vScale", __num(v) * 100); },
  get fauxBold() { return this.__style("fauxBold", false); },
  set fauxBold(v) { this.__set("fauxBold", !!v); },
  get fauxItalic() { return this.__style("fauxItalic", false); },
  set fauxItalic(v) { this.__set("fauxItalic", !!v); },
  get allCaps() { return this.__style("allCaps", false); },
  set allCaps(v) { this.__set("allCaps", !!v); },
  get smallCaps() { return this.__style("smallCaps", false); },
  set smallCaps(v) { this.__set("smallCaps", !!v); },
  get superscript() { return this.__style("baseline", "normal") === "superscript"; },
  set superscript(v) {
    // The pending document reads the same canonical baseline that setValue will apply.
    if (v) this.__set("baseline", "superscript");
    else if (this.superscript) this.__set("baseline", "normal");
  },
  get subscript() { return this.__style("baseline", "normal") === "subscript"; },
  set subscript(v) {
    if (v) this.__set("baseline", "subscript");
    else if (this.subscript) this.__set("baseline", "normal");
  },
  // Automatic kerning: `kerning` is "metrics", "optical" or a manual amount (no automatic kerning).
  get autoKernType() {
    var k = this.__style("kerning", "metrics");
    if (k === "optical") return AutoKernType.OPTICAL_KERN;
    if (k === "metrics") return AutoKernType.METRIC_KERN;
    return AutoKernType.NO_AUTO_KERN;
  },
  set autoKernType(v) {
    // "none" is decided per character by the document being written (`textdoc` in model.rs):
    // manual amounts stay, metrics and optical become 0. A new layer reads it as 0.
    var map = { 11412: "none", 11413: "metrics", 11414: "optical" };
    if (typeof v !== "number" || !Object.prototype.hasOwnProperty.call(map, v)) throw __err("Bad AutoKernType value " + v);
    var pending = this.__changed.kerning;
    if (v === AutoKernType.NO_AUTO_KERN && pending !== undefined) {
      // A pending mode already covers every character, so leaving it means 0 everywhere.
      if (pending === "metrics" || pending === "optical") this.__set("kerning", 0);
      return;
    }
    this.__set("kerning", map[v]);
  },
  get tsume() { return this.__style("tsume", 0); },
  set tsume(v) { this.__set("tsume", __num(v)); },
  get boxText() { return !!this.__base?.box_size; },
  get pointText() { return !this.boxText; },
  get boxTextSize() { return this.__base?.box_size ? this.__base.box_size.slice() : undefined; },
  set boxTextSize(v) {
    var p = this.boxTextPos || [0, 0];
    this.__set("box", [p[0], p[1], v[0], v[1]]);
  },
  get boxTextPos() { return this.__base?.box_size ? this.__base.box_pos.slice() : undefined; },
  get startIndent() { return this.__style("indentLeft", 0); },
  set startIndent(v) { this.__set("indentLeft", __num(v)); },
  get endIndent() { return this.__style("indentRight", 0); },
  set endIndent(v) { this.__set("indentRight", __num(v)); },
  get firstLineIndent() { return this.__style("indentFirst", 0); },
  set firstLineIndent(v) { this.__set("indentFirst", __num(v)); },
  get spaceBefore() { return this.__style("spaceBefore", 0); },
  set spaceBefore(v) { this.__set("spaceBefore", __num(v)); },
  get spaceAfter() { return this.__style("spaceAfter", 0); },
  set spaceAfter(v) { this.__set("spaceAfter", __num(v)); },
  resetCharStyle: function () {
    var d = { font: "Inter", style: "Regular", size: 72, fill: [1, 1, 1, 1], stroke: [0, 0, 0, 1], strokeWidth: 0, applyFill: true,
      applyStroke: false, tracking: 0, leading: "auto", baselineShift: 0, hScale: 100, vScale: 100, tsume: 0, fauxBold: false,
      fauxItalic: false, allCaps: false, smallCaps: false };
    for (var k in d) this.__changed[k] = d[k];
  },
  resetParagraphStyle: function () {
    var d = { justify: "left", indentLeft: 0, indentRight: 0, indentFirst: 0, spaceBefore: 0, spaceAfter: 0 };
    for (var k in d) this.__changed[k] = d[k];
  },
  toString: function () { return this.__text; },
  // `layer.setText` attributes to apply.
  __attrs: function () {
    var a = {};
    for (var k in this.__changed) a[k] = this.__changed[k];
    if (this.__textSet || !this.__base || this.__text !== this.__base.text) a.text = this.__text;
    return a;
  },
};

// ------------------------------------------------------------------ properties

function __propOf(layer, info) {
  if (!info) return null;
  if (info.isLayer) return layer;
  if (info.marker) return layer.marker;
  if (info.absent) return __absentGroup(layer, info);
  if (info.kind === "group") return info.isMask ? new MaskPropertyGroup(layer, info.uid) : new PropertyGroup(layer, info.uid);
  return new Property(layer, info.uid);
}

// A top-level slot After Effects always has and this layer does not use yet (Layer Styles before
// any style, Data, Sets…): an empty group, so loops over `numProperties` meet no null.
function __absentGroup(layer, info) {
  var g = {
    __kind: "PropertyGroup",
    get name() { return info.name; },
    get matchName() { return info.matchName; },
    get propertyIndex() { return info.index; },
    get propertyDepth() { return 1; },
    get propertyType() { return PropertyType.NAMED_GROUP; },
    get parentProperty() { return layer; },
    get numProperties() { return 0; },
    get enabled() { return true; },
    get active() { return layer.enabled; },
    get canSetEnabled() { return false; },
    get isModified() { return false; },
    get isEffect() { return false; },
    get isMask() { return false; },
    get elided() { return false; },
    get selected() { return false; },
    property: function () { return null; },
    propertyGroup: function (n) { return n === undefined || n === 1 ? layer : null; },
    canAddProperty: function () { return false; },
    addProperty: function (n) { throw __err("Can not add \"" + n + "\" to \"" + info.name + "\""); },
    toString: function () { return "[object PropertyGroup]"; },
  };
  // Callable like any group: `layer.property(7)(1)` is `.property(1)`, null.
  var f = function (k) { return g.property(k); };
  delete f.name;
  delete f.length;
  for (const k of Object.getOwnPropertyNames(g)) Object.defineProperty(f, k, Object.getOwnPropertyDescriptor(g, k));
  return f;
}

function PropertyBase() {}
PropertyBase.prototype = {
  __info: function () { return __get("node", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid }); },
  __ref: function (p) {
    p = p || {};
    p.comp = this.__layer.__comp;
    p.layer = this.__layer.__id;
    p.prop = this.__uid;
    return p;
  },
  get name() { return this.__info().name; },
  set name(v) {
    var i = this.__info();
    if (!i.instance) throw __err("Can not set the name of \"" + i.name + "\": it is not an indexed group member");
    __call("prop.renameGroup", this.__ref({ name: String(v) }));
  },
  get matchName() { return this.__info().matchName; },
  get propertyIndex() { return this.__info().index; },
  get propertyDepth() { return this.__info().depth; },
  get propertyType() { return PropertyType[this.__info().propertyType]; },
  get parentProperty() {
    var i = this.__info();
    if (i.depth <= 1) return this.__layer;
    return __propOf(this.__layer, __get("node", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: i.parent }));
  },
  get isModified() { return !!this.__info().isModified; },
  get canSetEnabled() { return !!this.__info().canSetEnabled; },
  get enabled() { return this.__info().enabled !== false; },
  set enabled(v) {
    if (!this.canSetEnabled) throw __err("Can not set enabled on \"" + this.name + "\"");
    __call("prop.setGroupEnabled", this.__ref({ value: !!v }));
  },
  get active() { return this.enabled && this.__layer.enabled; },
  get elided() { return false; },
  get isEffect() { return !!this.__info().isEffect; },
  get isMask() { return !!this.__info().isMask; },
  get selected() {
    var c = __get("item", { id: this.__layer.__comp }).selectedProperties;
    for (const elem of c) if (elem[0] === this.__layer.__id && elem[1] === this.__uid) return true;
    return false;
  },
  set selected(v) {
    var ref = { comp: this.__layer.__comp, layer: this.__layer.__id, prop: this.__uid };
    if (v) __call("prop.select", { comp: ref.comp, layer: ref.layer, prop: ref.prop, add: true });
    else __call("prop.deselect", ref);
  },
  propertyGroup: function (n) {
    var p = this;
    n = n === undefined ? 1 : n;
    for (var i = 0; i < n && p; i++) p = p.parentProperty;
    return p || null;
  },
  remove: function () { __call("prop.removeGroup", this.__ref()); },
  moveTo: function (i) { __call("prop.moveGroup", this.__ref({ index: __num(i, "index") })); },
  duplicate: function () {
    var r = __call("prop.duplicateGroup", this.__ref());
    return __propOf(this.__layer, __get("node", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: r.prop }));
  },
  toString: function () { return "[object " + this.__kind + "]"; },
};

function PropertyGroup(layer, uid) {
  this.__layer = layer;
  this.__uid = uid;
  this.__kind = "PropertyGroup";
  return __callable(this);
}
PropertyGroup.prototype = Object.create(PropertyBase.prototype);
PropertyGroup.prototype.constructor = PropertyGroup;
Object.defineProperty(PropertyGroup.prototype, "numProperties", { get: function () { return this.__info().numProperties; } });
// An effect's Compositing Options. EffectCraft has no per-effect masks or opacity, so scripts read
// what is true of every effect (no masks, 100 %) and get an error when they ask for more.
function __effectOptions(fx) {
  function leaf(name, matchName, more) {
    return Object.assign({ name: name, matchName: matchName, numProperties: 0, property: function () { return null; } }, more);
  }
  var masks = leaf("Masks", "ADBE Effect Mask Parade", { addProperty: function () { throw __err("masks on a single effect are not supported"); } });
  var opacity = leaf("Effect Opacity", "ADBE Effect Mask Opacity", {
    value: 100, numKeys: 0, expression: "",
    setValue: function (v) { if (Number(v) !== 100) throw __err("Effect Opacity other than 100 is not supported"); }
  });
  var kids = [masks, opacity];
  return leaf("Compositing Options", "ADBE Effect Built In Params", {
    numProperties: 2, propertyGroup: function () { return fx; },
    property: function (k) { return (typeof k === "number" ? kids[k - 1] : kids.find(function (c) { return c.name === k || c.matchName === k; })) || null; }
  });
}
// A camera's or light's Opacity: After Effects keeps it hidden in Transform, always 100 %.
function __hiddenOpacity(transform) {
  return {
    name: "Opacity", matchName: "ADBE Opacity", value: 100, numKeys: 0, selectedKeys: [], expression: "", expressionEnabled: false, canSetExpression: false,
    isTimeVarying: false, propertyValueType: PropertyValueType.OneD, propertyType: PropertyType.PROPERTY, propertyDepth: 2, parentProperty: transform,
    valueAtTime: function () { return 100; }, setValue: function () { throw __err("\"Opacity\" can not be set: it is hidden on this layer"); }
  };
}
PropertyGroup.prototype.property = function (key) {
  if (key === undefined || key === null) throw __err("property(): missing name or index");
  var k = typeof key === "number" ? key : String(key);
  if ((k === "ADBE Effect Built In Params" || k === "Compositing Options") && this.isEffect) return __effectOptions(this);
  var p = __propOf(this.__layer, __get("child", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid, key: k }));
  return p === null && /^(ADBE )?opacity$/i.test(k) && this.matchName === "ADBE Transform Group" ? __hiddenOpacity(this) : p;
};
PropertyGroup.prototype.canAddProperty = function (name) {
  var r = __get("resolveAdd", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid, name: String(name) });
  return !r.error;
};
PropertyGroup.prototype.addProperty = function (name) {
  var L = this.__layer;
  // Skew Axis comes with Skew; scripts written for After Effects add both.
  if (name === "ADBE Text Skew Axis" && this.property("ADBE Text Skew")) return this.property(name);
  var r = __get("resolveAdd", { comp: L.__comp, layer: L.__id, uid: this.__uid, name: String(name) });
  if (r.error) throw __err(r.error);
  var uid;
  if (r.kind === "effect") uid = __call("effect.apply", { comp: L.__comp, layers: [L.__id], effect: r.effect }).effects[0];
  else if (r.kind === "mask") uid = __call("layer.addMask", { comp: L.__comp, layer: L.__id }).mask;
  else if (r.kind === "shape") {
    var p = { comp: L.__comp, layer: L.__id, kind: r.shape };
    if (r.group !== null && r.group !== undefined) p.group = r.group;
    uid = __call("layer.addShapeItem", p).uid;
    if (r.shape === "repeater") {
      // Added by a script it is one copy in place; three copies side by side is what the menu adds.
      var rep = __propOf(L, __get("node", { comp: L.__comp, layer: L.__id, uid: uid }));
      rep.property("ADBE Vector Repeater Copies").setValue(1);
      rep.property("ADBE Vector Repeater Transform").property("ADBE Vector Repeater Position").setValue([0, 0]);
      return rep;
    }
  } else if (r.kind === "existing") {
    uid = r.uid;
  } else if (r.kind === "dash") {
    // Dash/Gap 2 and 3 come as a pair: add pairs until the one asked for exists.
    var dp = { comp: L.__comp, layer: L.__id, prop: r.stroke };
    for (var n = 0; n < 3 && !this.property(name); n++) __call("shape.dashes.add", dp);
    var added = this.property(name);
    if (!added) throw __err("Can not add \"" + name + "\" to Dashes");
    return added;
  } else if (r.kind === "animator") {
    uid = __call("layer.addTextAnimator", { comp: L.__comp, layer: L.__id, properties: [] }).animator;
  } else if (r.kind === "animatorProperty") {
    var added = __call("layer.addTextAnimatorProperty", { comp: L.__comp, layer: L.__id, animator: r.animator, property: r.property });
    return this.property(added.index);
  } else if (r.kind === "selector") {
    var n0 = this.numProperties;
    __call("layer.addTextSelector", { comp: L.__comp, layer: L.__id, animator: r.animator, kind: r.selector });
    return this.property(n0 + 1);
  } else throw __err("Can not add \"" + name + "\" here");
  return __propOf(L, __get("node", { comp: L.__comp, layer: L.__id, uid: uid }));
};

function MaskPropertyGroup(layer, uid) {
  this.__layer = layer;
  this.__uid = uid;
  this.__kind = "MaskPropertyGroup";
  return __callable(this);
}
MaskPropertyGroup.prototype = Object.create(PropertyGroup.prototype);
MaskPropertyGroup.prototype.constructor = MaskPropertyGroup;
(function () {
  var modes = { "None": 6812, "Add": 6813, "Subtract": 6814, "Intersect": 6815, "Lighten": 6816, "Darken": 6817, "Difference": 6818 };
  function mask(o) { return { comp: o.__layer.__comp, layer: o.__layer.__id, mask: o.__uid }; }
  Object.defineProperty(MaskPropertyGroup.prototype, "maskMode", {
    get: function () { return modes[this.__info().maskMode]; },
    set: function (v) {
      var p = mask(this);
      for (var k in modes) if (modes[k] === v) p.mode = k;
      if (!p.mode) throw __err("Bad MaskMode value " + v);
      __call("layer.mask.mode", p);
    },
  });
  Object.defineProperty(MaskPropertyGroup.prototype, "inverted", {
    get: function () { return !!this.__info().inverted; },
    set: function (v) { var p = mask(this); p.value = !!v; __call("layer.mask.invert", p); },
  });
  Object.defineProperty(MaskPropertyGroup.prototype, "locked", {
    get: function () { return !!this.__info().locked; },
    set: function (v) { var p = mask(this); p.value = !!v; __call("layer.mask.lock", p); },
  });
  Object.defineProperty(MaskPropertyGroup.prototype, "color", { get: function () { return this.__info().color; } });
  MaskPropertyGroup.prototype.remove = function () { __call("layer.mask.remove", mask(this)); };
})();

function Property(layer, uid) {
  this.__layer = layer;
  this.__uid = uid;
  this.__kind = "Property";
  return __callable(this);
}
Property.prototype = Object.create(PropertyBase.prototype);
Property.prototype.constructor = Property;
Property.prototype.property = function () { return null; };
(function () {
  var P = Property.prototype;
  function def(name, get, set) { Object.defineProperty(P, name, { get: get, set: set }); }
  def("propertyValueType", function () { return PropertyValueType[this.__info().valueType]; });
  def("value", function () { return this.valueAtTime(this.__layer.containingComp.time, false); });
  def("numKeys", function () { return this.__info().numKeys; });
  def("expression", function () { return this.__info().expression; }, function (v) {
    if (!this.canSetExpression) throw __err("Can not set an expression on \"" + this.name + "\"");
    __call("prop.setExpression", this.__ref({ expression: String(v) }));
  });
  def("expressionEnabled", function () { return !!this.__info().expressionEnabled; }, function (v) {
    __call("prop.setExpression", this.__ref({ enabled: !!v }));
  });
  def("expressionError", function () {
    // Evaluated at the comp's current time, so a runtime error or a non-finite result shows too.
    return this.expression ? __get("exprError", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid }) : "";
  });
  def("canSetExpression", function () { return !!this.__info().canSetExpression; });
  def("canVaryOverTime", function () { return !!this.__info().canVaryOverTime; });
  def("isTimeVarying", function () { var i = this.__info(); return i.numKeys > 0 || !!i.expressionEnabled; });
  def("isSpatial", function () { return !!this.__info().spatial; });
  def("unitsText", function () { return this.__info().ui; });
  def("hasMin", function () { return this.__info().min !== undefined; });
  def("hasMax", function () { return this.__info().max !== undefined; });
  def("minValue", function () { var i = this.__info(); if (i.min === undefined) throw __err("property has no minimum"); return i.min; });
  def("maxValue", function () { var i = this.__info(); if (i.max === undefined) throw __err("property has no maximum"); return i.max; });
  def("dimensionsSeparated", function () { return !!this.__info().separated; }, function (v) {
    __call("prop.separateDimensions", { comp: this.__layer.__comp, layer: this.__layer.__id, value: !!v });
  });
  def("isSeparationFollower", function () { return !!this.__info().separationFollower; });
  def("isSeparationLeader", function () { return this.__info().matchId === "position" && this.__info().depth === 2; });
  def("separationDimension", function () { var m = this.__info().matchId; return m === "positionY" ? 1 : m === "positionZ" ? 2 : 0; });
  def("separationLeader", function () { return this.isSeparationFollower ? this.parentProperty.property("ADBE Position") : null; });
  def("selectedKeys", function () { return this.__keys("selected"); });
  def("isDropdownEffect", function () { return false; });
  // An Essential Property's original: a property inside the precomp, or the layer of a Media Replacement.
  def("essentialPropertySource", function () {
    var s = __get("essentialSource", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid });
    return s ? (s.prop ? __propOf(__layer(s.comp, s.layer), s.prop) : __layer(s.comp, s.layer)) : null;
  });
  // A Dropdown Menu Control's menu items; returns the property, as in After Effects.
  P.setPropertyParameters = function (items) {
    __call("effect.editDropdown", this.__ref({ items: Array.prototype.map.call(items, String) }));
    return this;
  };

  // Essential Graphics: expose this property in `comp` (its own composition).
  P.canAddToMotionGraphicsTemplate = function (comp) {
    if (!comp || comp.__id !== this.__layer.__comp) return false;
    return __call("essential.canAdd", this.__ref()).ok === true;
  };
  P.addToMotionGraphicsTemplateAs = function (comp, name) {
    if (!this.canAddToMotionGraphicsTemplate(comp)) return false;
    var p = this.__ref();
    if (name !== undefined && name !== null) p.name = String(name);
    __call("essential.addProperty", p);
    return true;
  };
  P.addToMotionGraphicsTemplate = function (comp) { return this.addToMotionGraphicsTemplateAs(comp); };
  P.getSeparationFollower = function (dim) {
    return this.parentProperty.property(["ADBE Position_0", "ADBE Position_1", "ADBE Position_2"][dim]);
  };
  P.__keys = function (field) { return __get("keys", { field: field, comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid }); };
  P.__key = function (i) {
    i = __num(i, "keyIndex");
    // Only the key asked for: fetching the whole list made every key call linear (#814).
    var r = i >= 1 && Math.floor(i) === i ? __get("keys", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid, index: i - 1 }) : null;
    if (!r?.key) throw __err("keyIndex " + i + " is out of range 1.." + (r ? r.count : this.numKeys));
    return r.key;
  };
  // Script value → engine JSON for `prop.set` / `prop.addKey`.
  P.__toEngine = function (v, info, time) {
    var t = info.valueType;
    if (t === "TEXT_DOCUMENT") {
      var td = v instanceof TextDocument ? v : new TextDocument(String(v));
      return __get("textdoc", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid, time: time, attrs: td.__attrs() });
    }
    if (t === "SHAPE") {
      if (!v?.vertices) throw __err("value must be a Shape");
      var n = v.vertices.length;
      function fit(a) { var o = []; for (var i = 0; i < n; i++) o.push(a?.[i] ? [a[i][0], a[i][1]] : [0, 0]); return o; }
      return { vertices: fit(v.vertices), in_tangents: fit(v.inTangents), out_tangents: fit(v.outTangents), closed: v.closed !== false };
    }
    if (t === "LAYER_INDEX") {
      var idx = v?.__id !== undefined ? v.index : __num(v);
      if (!idx) return null;
      return this.__layer.containingComp.layer(idx).__id;
    }
    // A string parameter (a LUT or look file, a text field) takes the text, or a File's path (#3395).
    // A hidden one (Mesh Warp's mesh) stays refused by the key setters too, as by setValue.
    if (info.type === "string") {
      if (info.hidden) throw __err("\"" + info.name + "\" can not be set");
      return __str(v);
    }
    if (info.type === "enum") return __num(v) - (info.fromZero ? 0 : 1);
    if (info.type === "bool") return typeof v === "boolean" ? v : __num(v) !== 0;
    if (info.type === "color") {
      if (!(v instanceof Array) || v.length < 3) throw __err("value must be an array of 3 or 4 numbers");
      return [v[0], v[1], v[2], v.length > 3 ? v[3] : 1];
    }
    if (info.dims > 1) {
      if (!(v instanceof Array)) throw __err("value must be an array of " + info.dims + " numbers");
      // After Effects rejects an array of the wrong length instead of truncating or broadcasting it
      // (#1936). Two values for a 3-D property stay legal, as they are in After Effects: z is 0, for Scale 100.
      if (v.length !== info.dims && !(info.dims === 3 && v.length === 2)) throw __err("Array is not of the correct dimension");
      var o = [];
      for (var d = 0; d < info.dims; d++) o.push(d < v.length ? __num(v[d]) : info.matchName === "ADBE Scale" ? 100 : 0);
      return o;
    }
    // After Effects takes a one-number array for a one-number property.
    if (v instanceof Array && v.length === 1) v = v[0];
    if (v instanceof Array) throw __err("value must be a number, not an array");
    return __num(v) * (info.scale || 1);
  };
  P.__fromEngine = function (v, info) {
    if (info.scale) return v / info.scale;
    if (info.valueType === "TEXT_DOCUMENT") return TextDocument.__from(v);
    if (info.valueType === "SHAPE") {
      var s = new Shape();
      s.vertices = v.vertices;
      s.inTangents = v.inTangents;
      s.outTangents = v.outTangents;
      s.closed = v.closed;
      return s;
    }
    if (info.type === "color" && v instanceof Array) return v.slice();
    return v;
  };
  P.valueAtTime = function (t, preExpression) {
    var info = this.__info();
    var v = __get("value", { comp: this.__layer.__comp, layer: this.__layer.__id, uid: this.__uid, time: __num(t, "time"), pre: !!preExpression });
    return this.__fromEngine(v, info);
  };
  // A value or key on X or Y Rotation of a text animator turns the characters in 3D, as in After Effects; adding it does not.
  P.__turn3D = function (info) {
    if (/^ADBE Text Rotation [XY]$/.test(info.matchName)) __call("layer.enablePerChar3D", { comp: this.__layer.__comp, layer: this.__layer.__id });
  };
  P.setValue = function (v) {
    var info = this.__info();
    if (info.numKeys > 0) throw __err("Can not use setValue on \"" + info.name + "\": it has keyframes (use setValueAtTime or setValueAtKey)");
    // Path Direction has no control of its own (Reverse Path Direction flips it) but scripts set it, as in After Effects.
    if (info.hidden && info.matchName !== "ADBE Vector Shape Direction") throw __err("\"" + info.name + "\" can not be set");
    __call("prop.set", this.__ref({ value: this.__toEngine(v, info) }));
    this.__turn3D(info);
  };
  P.setValueAtTime = function (t, v) {
    var info = this.__info();
    t = __num(t, "time");
    __call("prop.addKey", this.__ref({ time: t, timeBase: "comp", snapToFrame: false, value: this.__toEngine(v, info, t) }));
    this.__turn3D(info);
  };
  P.setValuesAtTimes = function (ts, vs) {
    if (!(ts instanceof Array) || !(vs instanceof Array) || ts.length !== vs.length) throw __err("setValuesAtTimes: times and values must be arrays of the same length");
    for (var i = 0; i < ts.length; i++) this.setValueAtTime(ts[i], vs[i]);
  };
  P.setValueAtKey = function (i, v) {
    var k = this.__key(i), info = this.__info();
    __call("keys.set", this.__ref({ time: k.layerTime, value: this.__toEngine(v, info, k.time) }));
  };
  P.addKey = function (t) {
    t = __num(t, "time");
    var i = __call("prop.addKey", this.__ref({ time: t, timeBase: "comp", snapToFrame: false })).index + 1;
    this.__turn3D(this.__info());
    return i;
  };
  P.nearestKeyIndex = function (t) {
    var k = this.__keys("times"), best = 0, d = Infinity;
    if (!k.length) throw __err("\"" + this.name + "\" has no keyframes");
    for (var i = 0; i < k.length; i++) {
      var e = Math.abs(k[i] - t);
      if (e < d) { d = e; best = i + 1; }
    }
    return best;
  };
  P.keyTime = function (i) { return this.__key(i).time; };
  P.keyValue = function (i) { return this.__fromEngine(this.__key(i).value, this.__info()); };
  // Run a keyframe command that acts on the selected keys on key `i` only; the user's key
  // selection stays as it was, as with After Effects' per-key methods.
  P.__keyCmd = function (i, id, params) {
    this.__key(i);
    params = params || {};
    params.comp = this.__layer.__comp;
    params.__keys = [{ layer: this.__layer.__id, prop: this.__uid, index: __num(i) - 1 }];
    return __call(id, params);
  };
  P.removeKey = function (i) { this.__keyCmd(i, "keys.delete"); };
  // EffectCraft extension: remove an inclusive range with one engine edit instead of
  // cloning the project for every removed key. Indices are one-based as in removeKey.
  P.removeKeys = function (first, last) {
    var count = this.__keys("count");
    first = __num(first, "first key");
    last = __num(last, "last key");
    if (!Number.isInteger(first) || !Number.isInteger(last) || first < 1 || last < first || last > count)
      throw __err("removeKeys: key range is out of bounds");
    var targets = [];
    for (var i = first; i <= last; i++)
      targets.push({ layer: this.__layer.__id, prop: this.__uid, index: i - 1 });
    return __call("keys.delete", { comp: this.__layer.__comp, __keys: targets });
  };
  P.keyInInterpolationType = function (i) { return KeyframeInterpolationType[this.__key(i).inInterp]; };
  P.keyOutInterpolationType = function (i) { return KeyframeInterpolationType[this.__key(i).outInterp]; };
  // Values that don't interpolate (checkboxes, popups, text) only hold.
  P.isInterpolationTypeValid = function (t) { return t === 6614 || ((t === 6612 || t === 6613) && this.__info().interpolates !== false); };
  P.setInterpolationTypeAtKey = function (i, inType, outType) {
    if (outType === undefined) outType = inType;
    if (!__interpKey[inType] || !__interpKey[outType]) throw __err("Bad KeyframeInterpolationType");
    this.__keyCmd(i, "keys.interpolation", { "in": __interpKey[inType], out: __interpKey[outType] });
  };
  P.keyInTemporalEase = function (i) { var z = this.__info().scale || 1; return this.__key(i).inEase.map(function (e) { return new KeyframeEase(e.speed / z, e.influence); }); };
  P.keyOutTemporalEase = function (i) { var z = this.__info().scale || 1; return this.__key(i).outEase.map(function (e) { return new KeyframeEase(e.speed / z, e.influence); }); };
  P.setTemporalEaseAtKey = function (i, inEase, outEase) {
    if (outEase === undefined) outEase = inEase;
    if (!(inEase instanceof Array) || !(outEase instanceof Array)) throw __err("setTemporalEaseAtKey: eases must be arrays of KeyframeEase");
    var z = this.__info().scale || 1;
    function sp(a) { return a.map(function (e) { return __num(e.speed, "speed") * z; }); }
    function inf(a) {
      return a.map(function (e) {
        var x = __num(e.influence, "influence");
        if (x < 0.1 || x > 100) throw __err("influence must be between 0.1 and 100");
        return x;
      });
    }
    this.__keyCmd(i, "keys.velocity", { inSpeed: sp(inEase), inInfluence: inf(inEase), outSpeed: sp(outEase), outInfluence: inf(outEase) });
  };
  P.keyTemporalContinuous = function (i) { return !!this.__key(i).continuous; };
  P.setTemporalContinuousAtKey = function (i, b) { this.__keyCmd(i, "keys.interpolation", { continuous: !!b }); };
  P.keyTemporalAutoBezier = function (i) { return !!this.__key(i).autoBezier; };
  P.setTemporalAutoBezierAtKey = function (i, b) { this.__keyCmd(i, "keys.interpolation", { autoBezier: !!b }); };
  P.keyRoving = function (i) { return !!this.__key(i).roving; };
  P.setRovingAtKey = function (i, b) { this.__keyCmd(i, "keys.interpolation", { roving: !!b }); };
  P.keyInSpatialTangent = function (i) { return this.__key(i).spatialIn.slice(0, this.__info().dims); };
  P.keyOutSpatialTangent = function (i) { return this.__key(i).spatialOut.slice(0, this.__info().dims); };
  P.keySpatialContinuous = function (i) { return !!this.__key(i).spatialContinuous; };
  P.keySpatialAutoBezier = function (i) { return !!this.__key(i).spatialAutoBezier; };
  P.setSpatialTangentsAtKey = function (i, inT, outT) {
    var k = this.__key(i);
    __call("keys.setSpatialTangents", this.__ref({ time: k.layerTime, "in": inT, out: outT === undefined ? inT : outT }));
  };
  P.setSpatialContinuousAtKey = function (i, b) { this.__keyCmd(i, "keys.interpolation", { spatial: b ? "continuousBezier" : "bezier" }); };
  P.setSpatialAutoBezierAtKey = function (i, b) { this.__keyCmd(i, "keys.interpolation", { spatial: b ? "autoBezier" : "bezier" }); };
  P.keySelected = function (i) { return !!this.__key(i).selected; };
  P.setSelectedAtKey = function (i, b) {
    var k = this.__key(i);
    if (b) {
      __call("keys.select", { comp: this.__layer.__comp, add: true, keys: [{ layer: this.__layer.__id, prop: this.__uid, time: k.layerTime }] });
    } else {
      var keep = [], all = this.__keys();
      for (var j = 0; j < all.length; j++) if (all[j].selected && j !== i - 1) keep.push({ layer: this.__layer.__id, prop: this.__uid, time: all[j].layerTime });
      __call("keys.select", { comp: this.__layer.__comp, keys: keep });
    }
  };
  P.keyLabel = function () { return 0; };
  P.setLabelAtKey = function () {};
})();

// Layer / composition markers (`layer.marker`, `comp.markerProperty`): keyframes are markers.
function MarkerProperty(comp, layer) {
  this.__compId = comp;
  this.__layerRef = layer;
  this.__kind = "Property";
}
MarkerProperty.prototype = {
  constructor: MarkerProperty,
  __p: function (o) {
    o = o || {};
    o.comp = this.__compId;
    if (this.__layerRef) o.layer = this.__layerRef.__id;
    return o;
  },
  __list: function () { return __get("markers", this.__p()); },
  get name() { return "Marker"; },
  get matchName() { return "ADBE Marker"; },
  get propertyValueType() { return PropertyValueType.MARKER; },
  get propertyType() { return PropertyType.PROPERTY; },
  get numKeys() { return this.__list().length; },
  get value() { return null; },
  get canSetExpression() { return false; },
  // It takes no expression; scripts that go through every property read these.
  get expression() { return ""; },
  set expression(v) { throw __err("Can not set an expression on \"Marker\""); },
  get expressionEnabled() { return false; },
  get expressionError() { return ""; },
  get canVaryOverTime() { return true; },
  get isTimeVarying() { return this.numKeys > 0; },
  get parentProperty() { return this.__layerRef || null; },
  // Markers are hold keys with no easing: what After Effects reports, so key-copying scripts can read them;
  // setting the interpolation of a marker changes nothing.
  keyInInterpolationType: function (i) { this.__at(i); return KeyframeInterpolationType.HOLD; },
  keyOutInterpolationType: function (i) { this.__at(i); return KeyframeInterpolationType.HOLD; },
  keyInTemporalEase: function (i) { this.__at(i); return [new KeyframeEase(0, 16.666667)]; },
  keyOutTemporalEase: function (i) { this.__at(i); return [new KeyframeEase(0, 16.666667)]; },
  keyTemporalContinuous: function (i) { this.__at(i); return false; },
  keyTemporalAutoBezier: function (i) { this.__at(i); return false; },
  keyRoving: function (i) { this.__at(i); return false; },
  setInterpolationTypeAtKey: function (i) { this.__at(i); },
  setTemporalEaseAtKey: function (i) { this.__at(i); },
  setTemporalContinuousAtKey: function (i) { this.__at(i); },
  setTemporalAutoBezierAtKey: function (i) { this.__at(i); },
  setRovingAtKey: function (i) { this.__at(i); },
  // shortcut: EffectCraft markers have no selection, so none is selected; keep one per marker if scripts need it.
  get selectedKeys() { return []; },
  keySelected: function (i) { this.__at(i); return false; },
  setSelectedAtKey: function (i) { this.__at(i); },
  __at: function (i) {
    var l = this.__list();
    if (i < 1 || i > l.length) throw __err("marker index " + i + " is out of range 1.." + l.length);
    return l[i - 1];
  },
  keyTime: function (i) { return this.__at(i).time; },
  keyValue: function (i) {
    var m = this.__at(i);
    var v = new MarkerValue(m.comment, m.chapter, m.url, m.frameTarget, m.cuePointName);
    v.duration = m.duration;
    v.eventCuePoint = m.eventCuePoint;
    v.label = m.label;
    v.protectedRegion = m.protectedRegion;
    v.__params = m.params || [];
    return v;
  },
  // The marker at or before `t` (markers hold); before the first one, the first; with none, an empty marker.
  valueAtTime: function (t) {
    t = __num(t, "time");
    var l = this.__list(), at = 0;
    if (!l.length) return new MarkerValue("");
    for (var i = 0; i < l.length; i++) if (l[i].time <= t + 1e-9) at = i;
    return this.keyValue(at + 1);
  },
  nearestKeyIndex: function (t) {
    var l = this.__list(), best = 0, d = Infinity;
    for (var i = 0; i < l.length; i++) if (Math.abs(l[i].time - t) < d) { d = Math.abs(l[i].time - t); best = i + 1; }
    if (!best) throw __err("there are no markers");
    return best;
  },
  setValueAtTime: function (t, mv) {
    t = __num(t, "time");
    if (!(mv instanceof MarkerValue)) throw __err("value must be a MarkerValue");
    var p = this.__p({ time: t, duration: mv.duration || 0, comment: mv.comment, chapter: mv.chapter, url: mv.url, frameTarget: mv.frameTarget, protected: !!mv.protectedRegion, label: mv.label || 0 });
    p.cuePoint = (mv.cuePointName || mv.__params.length) ? { name: mv.cuePointName, navigation: !mv.eventCuePoint, params: mv.__params } : null;
    var l = this.__list(), at = -1;
    for (var i = 0; i < l.length; i++) if (Math.abs(l[i].time - t) < 1e-6) at = i;
    if (at >= 0) p.index = at;
    else p["new"] = true;
    __call("markers.set", p);
  },
  setValueAtKey: function (i, mv) { this.setValueAtTime(this.keyTime(i), mv); },
  removeKey: function (i) { this.__at(i); __call("markers.delete", this.__p({ index: i - 1 })); },
  toString: function () { return "[object Property]"; },
};

// ------------------------------------------------------------------ layers

function __layer(compId, id) {
  if (id === null || id === undefined) return null;
  var key = compId + ":" + id;
  if (Object.prototype.hasOwnProperty.call(__layerCache, key)) return __layerCache[key];
  var i = __get("layer", { comp: compId, layer: id }), layer;
  switch (i.kind) {
    case "text": layer = new TextLayer(compId, id); break;
    case "shape": layer = new ShapeLayer(compId, id); break;
    case "camera": layer = new CameraLayer(compId, id); break;
    case "light": layer = new LightLayer(compId, id); break;
    default: layer = new AVLayer(compId, id);
  }
  __layerCache[key] = layer;
  return layer;
}

function Layer() {}
Layer.prototype = {
  __init: function (comp, id, kind) {
    this.__comp = comp;
    this.__id = id;
    this.__kind = kind;
    return __callable(this);
  },
  __info: function () { return __get("layer", { comp: this.__comp, layer: this.__id }); },
  __p: function (o) {
    o = o || {};
    o.comp = this.__comp;
    o.layers = [this.__id];
    return o;
  },
  __p1: function (o) {
    o = o || {};
    o.comp = this.__comp;
    o.layer = this.__id;
    return o;
  },
  __switch: function (sw, v) { __call("layer.setSwitch", this.__p({ "switch": sw, value: !!v })); },
  toString: function () { return "[object " + this.__kind + "]"; },
  get id() { return this.__id; },
  get name() { return this.__info().name; },
  set name(v) { __call("layer.rename", this.__p1({ name: String(v) })); },
  get index() { return this.__info().index; },
  get matchName() { return this.__info().matchName; },
  get containingComp() { return __item(this.__comp); },
  get propertyDepth() { return 0; },
  get propertyType() { return PropertyType.INDEXED_GROUP; },
  get parentProperty() { return null; },
  get isModified() { return false; },
  get elided() { return false; },
  get isEffect() { return false; },
  get isMask() { return false; },
  get canSetEnabled() { return true; },
  get enabled() { return this.__info().enabled; },
  set enabled(v) { this.__switch("video", v); },
  get active() { return this.__info().active; },
  get solo() { return this.__info().solo; },
  set solo(v) { this.__switch("solo", v); },
  get locked() { return this.__info().locked; },
  set locked(v) { this.__switch("lock", v); },
  get shy() { return this.__info().shy; },
  set shy(v) { this.__switch("shy", v); },
  get audioEnabled() { return this.__info().audioEnabled; },
  set audioEnabled(v) { this.__switch("audio", v); },
  get hasVideo() { return this.__info().hasVideo; },
  get hasAudio() { return this.__info().hasAudio; },
  get audioActive() { var i = this.__info(); return i.hasAudio && i.audioEnabled; },
  get nullLayer() { return this.__info().nullLayer; },
  get isNameSet() { return true; },
  get inPoint() { return this.__info().inPoint; },
  set inPoint(v) { __call("layer.timing", this.__p({ "in": __num(v, "inPoint") })); },
  get outPoint() { return this.__info().outPoint; },
  set outPoint(v) { __call("layer.timing", this.__p({ out: __num(v, "outPoint") })); },
  get startTime() { return this.__info().startTime; },
  set startTime(v) { __call("layer.timing", this.__p({ start: __num(v, "startTime") })); },
  get stretch() { return this.__info().stretch; },
  set stretch(v) { __call("layer.timeStretch", this.__p({ percent: __num(v, "stretch") })); },
  get time() { return this.__info().time; },
  get label() { return this.__info().label; },
  set label(v) {
    var names = __get("labels");
    var n = names[__num(v, "label")];
    if (n === undefined) throw __err("label must be 0-16");
    __call("edit.label", this.__p({ label: n }));
  },
  get comment() { return this.__info().comment; },
  set comment(v) { __call("layer.setComment", this.__p({ comment: String(v) })); },
  get selected() { return this.__info().selected; },
  set selected(v) {
    var sel = this.containingComp.__info().selectedLayers;
    var on = sel.indexOf(this.__id) >= 0;
    if (!!v !== on) __call("layer.select", { comp: this.__comp, layers: [this.__id], toggle: true, keepProperties: true });
  },
  get selectedProperties() {
    var c = this.containingComp.__info().selectedProperties, out = [];
    for (const elem of c) if (elem[0] === this.__id) out.push(__propOf(this, __get("node", { comp: this.__comp, layer: this.__id, uid: elem[1] })));
    return out;
  },
  get parent() { var p = this.__info().parent; return p === null ? null : __layer(this.__comp, p); },
  set parent(v) { __call("layer.setParent", this.__p({ parent: v ? v.__id : null })); },
  setParentWithJump: function (v) { __call("layer.setParent", this.__p({ parent: v ? v.__id : null, compensate: false })); },
  // CAMERA_OR_POINT_OF_INTEREST is Orient Towards Camera on a 3D layer and Orient Towards Point of Interest on a camera or light;
  // a text layer in towards-camera mode reads back as CHARACTERS_TOWARD_CAMERA.
  get autoOrient() {
    var i = this.__info();
    return AutoOrientType[{ Off: "NO_AUTO_ORIENT", AlongPath: "ALONG_PATH", TowardsCamera: i.kind === "text" ? "CHARACTERS_TOWARD_CAMERA" : "CAMERA_OR_POINT_OF_INTEREST", TowardsPointOfInterest: "CAMERA_OR_POINT_OF_INTEREST" }[i.autoOrient]];
  },
  set autoOrient(v) {
    var m = { 4212: "off", 4213: "alongPath", 4214: "towardsPointOfInterest", 4215: "towardsCamera" }[v];
    if (!m) throw __err("Bad AutoOrientType value " + v);
    if (m === "towardsPointOfInterest") { var k = this.__info().kind; if (k !== "camera" && k !== "light") m = "towardsCamera"; }
    __call("layer.autoOrient", this.__p({ mode: m }));
  },
  get marker() { return new MarkerProperty(this.__comp, this); },
  get numProperties() { return __get("node", { comp: this.__comp, layer: this.__id, uid: 0 }).numProperties; },
  property: function (key) {
    if (key === undefined || key === null) throw __err("property(): missing name or index");
    if (key === "Marker" || key === "ADBE Marker" || key === "marker") return this.marker;
    var k = typeof key === "number" ? key : String(key);
    return __propOf(this, __get("child", { comp: this.__comp, layer: this.__id, uid: 0, key: k }));
  },
  propertyGroup: function () { return null; },
  canAddProperty: function () { return false; },
  addProperty: function (n) { throw __err("Can not add \"" + n + "\" to a layer: use a property group (Effects, Masks, Contents)"); },
  remove: function () { __call("edit.clear", this.__p()); },
  duplicate: function () {
    var before = this.containingComp.__info().layers;
    __call("edit.duplicate", this.__p());
    var after = this.containingComp.__info().layers;
    for (const elem of after) if (before.indexOf(elem) < 0) return __layer(this.__comp, elem);
    return null;
  },
  copyToComp: function (comp) {
    var c = __call("edit.copy", this.__p());
    var before = comp.__info().layers;
    __call("comp.open", { comp: comp.__id });
    __call("edit.paste", { comp: comp.__id });
    return c;
  },
  moveToBeginning: function () { __call("layer.arrange", this.__p({ to: "front" })); },
  moveToEnd: function () { __call("layer.arrange", this.__p({ to: "back" })); },
  moveBefore: function (other) {
    var me = this.index, to = other.index;
    __call("layer.arrange", this.__p({ to: "index", index: me < to ? to - 1 : to }));
  },
  moveAfter: function (other) {
    var me = this.index, to = other.index;
    __call("layer.arrange", this.__p({ to: "index", index: me < to ? to : to + 1 }));
  },
  activeAtTime: function (t) { var i = this.__info(); return i.enabled && t >= i.inPoint && t < i.outPoint; },
  applyPreset: function (f) { __call("anim.applyPreset", this.__p({ path: __str(f) })); },
};

// In After Effects a null layer has a solid source item; EffectCraft's nulls have none, so scripts get a
// stand-in that keeps its name. shortcut: not listed in app.project.items; make nulls real items if scripts need that.
var __nullSources = {};
function __nullSource(comp, id, layerName) {
  var key = comp + ":" + id;
  if (!__nullSources[key]) {
    var c = __item(comp);
    __nullSources[key] = { name: layerName, typeName: "Footage", comment: "", label: 1, selected: false,
      width: c.width, height: c.height, pixelAspect: c.pixelAspect, duration: 0, frameRate: 0, hasVideo: true, hasAudio: false,
      usedIn: [c], parentFolder: app.project.rootFolder, mainSource: { isStill: true, color: [1, 1, 1] }, remove: function () {} };
  }
  return __nullSources[key];
}

function AVLayer(comp, id) { return this.__init(comp, id, "AVLayer"); }
AVLayer.prototype = Object.create(Layer.prototype);
AVLayer.prototype.constructor = AVLayer;
(function () {
  var P = AVLayer.prototype;
  function def(name, get, set) { Object.defineProperty(P, name, { get: get, set: set }); }
  def("source", function () {
    var i = this.__info();
    return i.source == null && i.nullLayer ? __nullSource(this.__comp, this.__id, i.name) : __item(i.source);
  });
  // After Effects exposes the most common Transform properties directly on AVLayer.
  // Return the original Property object, not its current value: scripts can keyframe it.
  ["anchorPoint", "position", "scale", "rotation", "opacity"].forEach(function (name) {
    def(name, function () { return this.transform[name]; });
  });
  def("width", function () { return this.__info().width; });
  def("height", function () { return this.__info().height; });
  def("threeDLayer", function () { return this.__info().threeDLayer; }, function (v) { this.__switch("threeD", v); });
  def("adjustmentLayer", function () { return this.__info().adjustmentLayer; }, function (v) { this.__switch("adjustment", v); });
  def("guideLayer", function () { return this.__info().guideLayer; }, function (v) { this.__switch("guide", v); });
  def("motionBlur", function () { return this.__info().motionBlur; }, function (v) { this.__switch("motionBlur", v); });
  def("effectsActive", function () { return this.__info().effectsActive; }, function (v) { this.__switch("fx", v); });
  def("collapseTransformation", function () { return this.__info().collapse; }, function (v) { this.__switch("collapse", v); });
  def("preserveTransparency", function () { return this.__info().preserveTransparency; }, function (v) { this.__switch("preserveTransparency", v); });
  def("quality", function () { return LayerQuality[this.__info().quality.toUpperCase()]; }, function (v) {
    var q = __enumKey(LayerQuality, v);
    if (!q) throw __err("Bad LayerQuality value " + v);
    __call("layer.quality", this.__p({ quality: q.toLowerCase() }));
  });
  def("samplingQuality", function () { return LayerSamplingQuality[this.__info().samplingQuality.toUpperCase()]; }, function (v) {
    var q = __enumKey(LayerSamplingQuality, v);
    if (!q) throw __err("Bad LayerSamplingQuality value " + v);
    __call("layer.sampling", this.__p({ sampling: q.toLowerCase() }));
  });
  def("frameBlendingType", function () { return { Off: 4012, FrameMix: 4013, PixelMotion: 4014 }[this.__info().frameBlending]; }, function (v) {
    var m = { 4012: "off", 4013: "frameMix", 4014: "pixelMotion" }[v];
    if (!m) throw __err("Bad FrameBlendingType value " + v);
    __call("layer.frameBlending", this.__p({ mode: m }));
  });
  def("frameBlending", function () { return this.__info().frameBlending !== "Off"; });
  def("blendingMode", function () { return __blendNames[this.__info().blendingMode]; }, function (v) {
    __call("layer.setBlendMode", this.__p({ mode: __blendLabel(v) }));
  });
  def("trackMatteType", function () {
    var m = this.__info().trackMatte;
    return m ? __matteEnum[m.kind] : TrackMatteType.NO_TRACK_MATTE;
  }, function (v) {
    if (v === TrackMatteType.NO_TRACK_MATTE) { __call("layer.trackMatte", this.__p({ op: "none" })); return; }
    var k = __matteKind[v];
    if (!k) throw __err("Bad TrackMatteType value " + v);
    var m = this.__info().trackMatte;
    if (m) __call("layer.setTrackMatte", this.__p1({ matte: m.layer, kind: k }));
    else __call("layer.trackMatte", this.__p({ op: k }));
  });
  def("trackMatteLayer", function () { var m = this.__info().trackMatte; return m ? __layer(this.__comp, m.layer) : null; });
  def("hasTrackMatte", function () { return !!this.__info().trackMatte; });
  def("isTrackMatte", function () { return this.__info().isTrackMatte; });
  def("timeRemapEnabled", function () { return this.__info().timeRemapEnabled; }, function (v) {
    __call("layer.enableTimeRemap", this.__p({ value: !!v }));
  });
  def("canSetTimeRemapEnabled", function () { var s = this.source; return !!s && !(s instanceof FootageItem && s.mainSource.isStill); });
  def("canSetCollapseTransformation", function () { return true; });
  def("isNameFromSource", function () { var s = this.source; return !!s && s.name === this.name; });
  def("environmentLayer", function () { return false; });
  P.setTrackMatte = function (layer, type) {
    if (!layer || type === TrackMatteType.NO_TRACK_MATTE) { this.removeTrackMatte(); return; }
    var k = __matteKind[type];
    if (!k) throw __err("Bad TrackMatteType value " + type);
    __call("layer.setTrackMatte", this.__p1({ matte: layer.__id, kind: k }));
  };
  P.removeTrackMatte = function () { __call("layer.setTrackMatte", this.__p1({ matte: null })); };
  P.sourceRectAtTime = function (t, extents) {
    return __get("sourceRect", { comp: this.__comp, layer: this.__id, time: __num(t, "time"), extents: !!extents });
  };
  // Source ↔ comp points, through the layer's transform and its parents' at the comp's time (#808).
  function pointIn(layer, p, toComp) {
    return __get("pointConvert", { comp: layer.__comp, layer: layer.__id, point: [__num(p[0], "point"), __num(p[1], "point")], toComp: toComp, time: layer.containingComp.time });
  }
  P.sourcePointToComp = function (p) { return pointIn(this, p, true); };
  P.compPointToSource = function (p) { return pointIn(this, p, false); };
  // Replace the layer's source item, keeping every layer property (After Effects'
  // AVLayer.replaceSource). `fixExpressions` is accepted for compatibility: only AV sources are
  // replaced, so the property tree and the layer's name stay and expressions keep resolving.
  P.replaceSource = function (newSource, fixExpressions) {
    if (newSource?.__id === undefined) throw __err("replaceSource needs a project item");
    __call("layer.replaceSource", { comp: this.__comp, layers: [this.__id], item: newSource.__id, fixExpressions: !!fixExpressions });
    return null;
  };
  P.openInViewer = function () { __call("layer.openLayer", this.__p1()); return null; };
})();

function TextLayer(comp, id) { return this.__init(comp, id, "TextLayer"); }
TextLayer.prototype = Object.create(AVLayer.prototype);
TextLayer.prototype.constructor = TextLayer;
Object.defineProperty(TextLayer.prototype, "source", { get: function () { return null; } });

function ShapeLayer(comp, id) { return this.__init(comp, id, "ShapeLayer"); }
ShapeLayer.prototype = Object.create(AVLayer.prototype);
ShapeLayer.prototype.constructor = ShapeLayer;
Object.defineProperty(ShapeLayer.prototype, "source", { get: function () { return null; } });

function CameraLayer(comp, id) { return this.__init(comp, id, "CameraLayer"); }
CameraLayer.prototype = Object.create(Layer.prototype);
CameraLayer.prototype.constructor = CameraLayer;
// Camera scripts (Google Earth Studio exports among them) key `cameraLayer.position`,
// `.xRotation` and `.zoom` directly, as on AVLayer: return the live Property objects.
["pointOfInterest", "position", "orientation", "xRotation", "yRotation", "zRotation"].forEach(function (name) {
  Object.defineProperty(CameraLayer.prototype, name, { get: function () { return this.transform[name]; } });
});
// After Effects' own pick whip writes the group without its s.
Object.defineProperty(CameraLayer.prototype, "cameraOption", { get: function () { return this.cameraOptions; } });
["zoom", "depthOfField", "focusDistance", "aperture", "blurLevel"].forEach(function (name) {
  Object.defineProperty(CameraLayer.prototype, name, { get: function () { return this.cameraOptions[name]; } });
});

function LightLayer(comp, id) { return this.__init(comp, id, "LightLayer"); }
LightLayer.prototype = Object.create(Layer.prototype);
LightLayer.prototype.constructor = LightLayer;
Object.defineProperty(LightLayer.prototype, "lightType", {
  get: function () { return LightType[this.__info().lightType.toUpperCase()]; },
  set: function (v) {
    var k = __enumKey(LightType, v);
    if (!k) throw __err("Bad LightType value " + v);
    __call("layer.lightSettings", this.__p1({ kind: k.charAt(0) + k.substring(1).toLowerCase() }));
  },
});

// ------------------------------------------------------------------ collections

function LayerCollection(comp) {
  this.__comp = comp;
  return new Proxy(this, __coll);
}
LayerCollection.prototype = {
  constructor: LayerCollection,
  __ids: function () { return __get("item", { id: this.__comp }).layers; },
  get length() { return __get("layers", { id: this.__comp }).count; },
  __at: function (i) {
    var r = __get("layers", { id: this.__comp, index: i });
    return i >= 1 && i <= r.count ? __layer(this.__comp, r.id) : undefined;
  },
  __new: function (r) { return __layer(this.__comp, r.layer); },
  __dur: function (layer, duration) {
    if (duration !== undefined && duration !== null) {
      var i = layer.__info();
      __call("layer.timing", { comp: this.__comp, layers: [layer.__id], out: i.inPoint + __num(duration, "duration") });
    }
    return layer;
  },
  add: function (item, duration) {
    if (item?.id === undefined) throw __err("add(): expected an item");
    var l = this.__new(__call("layer.addItem", { comp: this.__comp, item: item.id, time: 0 }));
    return this.__dur(l, duration);
  },
  addSolid: function (color, name, width, height, pixelAspect, duration) {
    var p = { comp: this.__comp, color: [color[0], color[1], color[2]] };
    if (name !== undefined) p.name = String(name);
    if (width !== undefined) p.width = Math.round(__num(width, "width"));
    if (height !== undefined) p.height = Math.round(__num(height, "height"));
    if (pixelAspect !== undefined) p.pixelAspect = __num(pixelAspect, "pixelAspect");
    return this.__dur(this.__new(__call("layer.newSolid", p)), duration);
  },
  addNull: function (duration) { return this.__dur(this.__new(__call("layer.newNull", { comp: this.__comp })), duration); },
  addText: function (text) {
    var t = text instanceof TextDocument ? text : new TextDocument(text === undefined ? "" : String(text));
    var p = t.__attrs();
    p.comp = this.__comp;
    if (p.text === undefined) p.text = t.text;
    return this.__new(__call("layer.newText", p));
  },
  addBoxText: function (size, text) {
    var c = __get("item", { id: this.__comp });
    var w = size[0], h = size[1];
    var t = text instanceof TextDocument ? text : new TextDocument(text === undefined ? "" : String(text));
    var p = t.__attrs();
    p.comp = this.__comp;
    if (p.text === undefined) p.text = t.text;
    p.box = [(c.width - w) / 2, (c.height - h) / 2, w, h];
    return this.__new(__call("layer.newText", p));
  },
  addShape: function () { return this.__new(__call("layer.newShape", { comp: this.__comp, kind: "none" })); },
  addCamera: function (name, center) {
    var p = { comp: this.__comp, name: String(name) };
    if (center) p.poi = [center[0], center[1], 0];
    return this.__new(__call("layer.newCamera", p));
  },
  addLight: function (name, center) {
    var p = { comp: this.__comp, name: String(name), kind: "Point" };
    if (center) p.poi = [center[0], center[1], 0];
    return this.__new(__call("layer.newLight", p));
  },
  precompose: function (indices, name, moveAllAttributes) {
    var ids = this.__ids(), sel = [];
    for (const elem of indices) sel.push(ids[elem - 1]);
    var r = __call("layer.precompose", { comp: this.__comp, layers: sel, name: String(name), mode: moveAllAttributes === false ? "leave" : "move" });
    return __item(r.comp);
  },
  byName: function (name) {
    var ids = this.__ids();
    for (const elem of ids) {
      var l = __get("layer", { comp: this.__comp, layer: elem });
      if (l.name === name) return __layer(this.__comp, elem);
    }
    return null;
  },
  toString: function () { return "[object LayerCollection]"; },
};

function ItemCollection(folder) {
  this.__folder = folder;
  return new Proxy(this, __coll);
}
ItemCollection.prototype = {
  constructor: ItemCollection,
  __ids: function () {
    if (this.__folder === 0) return __get("project").items;
    return __get("item", { id: this.__folder }).children;
  },
  get length() { return this.__folder === 0 ? __get("items").count : this.__ids().length; },
  __at: function (i) {
    if (this.__folder === 0) {
      var r = __get("items", { index: i });
      return i >= 1 && i <= r.count ? __item(r.id) : undefined;
    }
    var ids = this.__ids();
    return i >= 1 && i <= ids.length ? __item(ids[i - 1]) : undefined;
  },
  __place: function (id) {
    if (this.__folder) __call("project.move", { items: [id], folder: this.__folder });
    return __item(id);
  },
  addComp: function (name, width, height, pixelAspect, duration, frameRate) {
    var r = __call("comp.new", {
      name: String(name), width: Math.round(__num(width, "width")), height: Math.round(__num(height, "height")),
      pixelAspect: __num(pixelAspect, "pixelAspect"), duration: __num(duration, "duration"), frameRate: __num(frameRate, "frameRate"), open: false,
    });
    return this.__place(r.comp);
  },
  addFolder: function (name) {
    var r = __call("project.newFolder", { name: String(name) });
    var id = r && typeof r === "object" ? (r.folder || r.item || r.id) : r;
    return this.__place(id);
  },
  toString: function () { return "[object ItemCollection]"; },
};

// ------------------------------------------------------------------ items

function __item(id) {
  if (id === null || id === undefined) return null;
  if (Object.prototype.hasOwnProperty.call(__itemCache, id)) return __itemCache[id];
  var item;
  if (id === 0) {
    item = new FolderItem(0);
  } else {
    var i = __get("item", { id: id });
    switch (i.kind) {
      case "comp": item = new CompItem(id); break;
      case "folder": item = new FolderItem(id); break;
      default: item = new FootageItem(id);
    }
  }
  __itemCache[id] = item;
  return item;
}

function Item() {}
Item.prototype = {
  __info: function () { return __get("item", { id: this.__id }); },
  toString: function () { return "[object " + this.__kind + "]"; },
  get id() { return this.__id; },
  get name() { return this.__info().name; },
  set name(v) { __call("project.rename", { item: this.__id, name: String(v) }); },
  get typeName() { return this.__info().typeName; },
  get comment() { return this.__info().comment; },
  set comment(v) { __call("project.setComment", { items: [this.__id], comment: String(v) }); },
  get label() { return this.__info().label; },
  set label(v) { __call("project.setLabel", { items: [this.__id], label: __num(v, "label") }); },
  get parentFolder() { return __item(this.__info().parent); },
  set parentFolder(f) { __call("project.move", { items: [this.__id], folder: f?.__id ? f.__id : null }); },
  get selected() { return this.__info().selected; },
  set selected(v) {
    var selection = __get("project").selection;
    var selected = selection.indexOf(this.__id) !== -1;
    if (!!v === selected) return;
    if (v) {
      __call("project.select", { items: [this.__id], add: true });
    } else {
      var id = this.__id;
      // Replace just this item, preserving the other Project panel selections and their order.
      __call("project.select", { items: selection.filter(function (item) { return item !== id; }) });
    }
  },
  get usedIn() { return this.__info().usedIn.map(function (c) { return __item(c); }); },
  remove: function () { __call("project.delete", { items: [this.__id] }); },
};

function AVItem() {}
AVItem.prototype = Object.create(Item.prototype);
(function () {
  function def(name, get, set) { Object.defineProperty(AVItem.prototype, name, { get: get, set: set }); }
  // `anchor: 0` (top left): After Effects' width and height setters resize the frame and leave the
  // layers at their coordinates. Re-anchoring the old frame in the new one belongs to the
  // Composition Settings dialog, which is what `comp.settings` defaults to (#1942).
  def("width", function () { return this.__info().width; }, function (v) { this.__settings({ width: Math.round(__num(v, "width")), anchor: 0 }); });
  def("height", function () { return this.__info().height; }, function (v) { this.__settings({ height: Math.round(__num(v, "height")), anchor: 0 }); });
  def("pixelAspect", function () { return this.__info().pixelAspect; }, function (v) { this.__settings({ pixelAspect: __num(v) }); });
  def("duration", function () { return this.__info().duration; }, function (v) { this.__settings({ duration: __num(v, "duration") }); });
  def("frameRate", function () { return this.__info().frameRate; }, function (v) { this.__settings({ frameRate: __num(v, "frameRate") }); });
  def("frameDuration", function () { var f = this.__info().frameRate; return f ? 1 / f : 0; }, function (v) { this.__settings({ frameRate: 1 / __num(v) }); });
  def("hasVideo", function () { return this.__info().hasVideo; });
  def("hasAudio", function () { return this.__info().hasAudio; });
  def("footageMissing", function () { return !!this.__info().footageMissing; });
  def("useProxy", function () { var p = this.__info().proxy; return !!p?.enabled; }, function (v) {
    if (!this.__info().proxy) throw __err("\"" + this.name + "\" has no proxy");
    __call("file.useProxy", { item: this.__id, on: !!v });
  });
  def("proxySource", function () {
    var p = this.__info().proxy;
    return p ? { isStill: !!p.isStill, file: p.file ? new File(p.file) : null, hasAlpha: false, toString: function () { return "[object FileSource]"; } } : null;
  });
  def("isMediaReplacementCompatible", function () { return false; });
  def("time", function () { return 0; });
})();
AVItem.prototype.__settings = function () { throw __err("can't change this item's settings from a script"); };

function CompItem(id) {
  this.__id = id;
  this.__kind = "CompItem";
}
CompItem.prototype = Object.create(AVItem.prototype);
CompItem.prototype.constructor = CompItem;
(function () {
  var P = CompItem.prototype;
  function def(name, get, set) { Object.defineProperty(P, name, { get: get, set: set }); }
  P.__settings = function (o) { o.comp = this.__id; __call("comp.settings", o); };
  def("typeName", function () { return "Composition"; });
  def("layers", function () { return new LayerCollection(this.__id); });
  def("numLayers", function () { return __get("layers", { id: this.__id }).count; });
  def("selectedLayers", function () { var c = this.__id; return this.__info().selectedLayers.map(function (l) { return __layer(c, l); }); });
  def("selectedProperties", function () {
    var c = this.__id, out = [];
    this.__info().selectedProperties.forEach(function (lp) {
      var L = __layer(c, lp[0]);
      out.push(__propOf(L, __get("node", { comp: c, layer: lp[0], uid: lp[1] })));
    });
    return out;
  });
  def("activeCamera", function () {
    var ids = this.__info().layers;
    for (const elem of ids) {
      var l = __get("layer", { comp: this.__id, layer: elem });
      if (l.kind === "camera" && l.enabled && l.active) return __layer(this.__id, elem);
    }
    return null;
  });
  def("time", function () { return this.__info().time; }, function (v) { __call("time.set", { comp: this.__id, time: __num(v, "time") }); });
  def("workAreaStart", function () { return this.__info().workAreaStart; }, function (v) {
    var i = this.__info();
    __call("comp.workArea", { comp: this.__id, start: __num(v), end: __num(v) + i.workAreaDuration });
  });
  def("workAreaDuration", function () { return this.__info().workAreaDuration; }, function (v) {
    var i = this.__info();
    __call("comp.workArea", { comp: this.__id, start: i.workAreaStart, end: i.workAreaStart + __num(v) });
  });
  def("bgColor", function () { return this.__info().bgColor; }, function (v) { this.__settings({ background: [v[0], v[1], v[2]] }); });
  def("displayStartTime", function () { return this.__info().displayStartTime; }, function (v) { this.__settings({ startTime: __num(v) }); });
  def("hideShyLayers", function () { return this.__info().hideShyLayers; }, function (v) { __call("comp.setSwitch", { comp: this.__id, "switch": "hideShy", value: !!v }); });
  def("motionBlur", function () { return this.__info().motionBlur; }, function (v) { __call("comp.setSwitch", { comp: this.__id, "switch": "motionBlur", value: !!v }); });
  def("frameBlending", function () { return this.__info().frameBlending; }, function (v) { __call("comp.setSwitch", { comp: this.__id, "switch": "frameBlending", value: !!v }); });
  def("draft3d", function () { return this.__info().draft3d; }, function (v) { __call("comp.setSwitch", { comp: this.__id, "switch": "draft3d", value: !!v }); });
  def("shutterAngle", function () { return this.__info().shutterAngle; }, function (v) { this.__settings({ shutterAngle: __num(v) }); });
  def("shutterPhase", function () { return this.__info().shutterPhase; }, function (v) { this.__settings({ shutterPhase: __num(v) }); });
  def("motionBlurSamplesPerFrame", function () { return this.__info().motionBlurSamplesPerFrame; }, function (v) { this.__settings({ motionBlurSamples: __num(v) }); });
  // The Adaptive Sample Limit of Composition Settings ▸ Advanced (16 to 256; a value outside, a negative one too, is clamped here).
  def("motionBlurAdaptiveSampleLimit", function () { return this.__info().motionBlurAdaptiveSampleLimit; }, function (v) { this.__settings({ adaptiveSampleLimit: Math.min(256, Math.max(16, Math.round(__num(v, "motionBlurAdaptiveSampleLimit")))) }); });
  def("preserveNestedFrameRate", function () { return this.__info().preserveNestedFrameRate; }, function (v) { this.__settings({ preserveFrameRate: !!v }); });
  def("preserveNestedResolution", function () { return this.__info().preserveNestedResolution; }, function (v) { this.__settings({ preserveResolution: !!v }); });
  // "ADBE Advanced 3d" is After Effects' name for Classic 3D (docs/aep-format.md); "ADBE Calder" is Advanced 3D.
  def("renderer", function () { return this.__info().renderer; }, function (v) {
    this.__settings({ renderer: String(v) === "ADBE Calder" ? "advanced3D" : "classic3D" });
  });
  def("renderers", function () { return ["ADBE Advanced 3d", "ADBE Calder"]; });
  def("markerProperty", function () { return new MarkerProperty(this.__id, null); });
  def("hasVideo", function () { return true; });
  P.layer = function (a, b) {
    if (typeof a === "number") {
      var r = __get("layers", { id: this.__id, index: a });
      if (b !== undefined) {
        // layer(otherLayer, relIndex)
        throw __err("layer(index, relIndex) is not supported");
      }
      if (a < 1 || a > r.count || Math.floor(a) !== a) throw __err("layer index " + a + " is out of range 1.." + r.count);
      return __layer(this.__id, r.id);
    }
    var ids = this.__info().layers;
    if (a?.__id !== undefined && typeof b === "number") {
      var j = a.index + b;
      return j >= 1 && j <= ids.length ? __layer(this.__id, ids[j - 1]) : null;
    }
    return new LayerCollection(this.__id).byName(String(a));
  };
  P.openInViewer = function () { __call("comp.open", { comp: this.__id }); return null; };
  P.duplicate = function () { return __item(__call("project.duplicate", { items: [this.__id] }).items[0]); };
  // Essential Graphics (templates are EffectCraft's open .ectemplate files).
  P.__eg = function () { return __call("essential.list", { comp: this.__id }); };
  P.__controllers = function () {
    var out = [];
    (function walk(list) {
      for (const elem of list) {
        if (elem.kind === "property" || elem.kind === "mirror" || elem.kind === "media") out.push(elem);
        if (elem.children) walk(elem.children);
      }
    })(this.__eg().controls);
    return out;
  };
  def("motionGraphicsTemplateName", function () { return this.__eg().name; }, function (v) {
    __call("essential.setName", { comp: this.__id, name: String(v) });
  });
  def("motionGraphicsTemplateControllerCount", function () { return this.__controllers().length; });
  P.getMotionGraphicsTemplateControllerName = function (i) {
    var c = this.__controllers();
    i = __num(i, "index");
    if (i < 1 || i > c.length) throw __err("controller index " + i + " is out of range 1.." + c.length);
    return c[i - 1].name;
  };
  P.setMotionGraphicsControllerName = function (i, name) {
    var c = this.__controllers();
    i = __num(i, "index");
    if (i < 1 || i > c.length) throw __err("controller index " + i + " is out of range 1.." + c.length);
    __call("essential.rename", { comp: this.__id, control: c[i - 1].id, name: String(name) });
    return String(name);
  };
  // After Effects' CompItem.saveFrameToPng(time, file): Composition ▸ Save Frame As ▸ File at
  // `time` (comp seconds), behind the scripting file gate like other writes (#816).
  P.saveFrameToPng = function (time, file) {
    var f = __str(file);
    if (!f) throw __err("saveFrameToPng: missing file");
    __file("checkWrite", f);
    __call("comp.saveFrameAs", { comp: this.__id, path: f, time: __num(time, "time") });
  };
  P.openInEssentialGraphics = function () { __call("comp.openInEssentialGraphics", { comp: this.__id }); };
  P.exportAsMotionGraphicsTemplate = function (overwrite, path) {
    var f = __str(path);
    if (!f) return false;
    if (!/\.[A-Za-z0-9]+$/.test(f)) f += ".ectemplate";
    if (!overwrite && JSON.parse(__file("exists", f)) === true) return false;
    if (this.__controllers().length === 0) return false;
    // The file gate applies to templates too (checked without touching the file).
    __file("checkWrite", f);
    __call("essential.exportTemplate", { comp: this.__id, path: f });
    return true;
  };
})();

function FootageItem(id) {
  this.__id = id;
  this.__kind = "FootageItem";
}
FootageItem.prototype = Object.create(AVItem.prototype);
FootageItem.prototype.constructor = FootageItem;
Object.defineProperty(FootageItem.prototype, "file", {
  get: function () { var f = this.__info().file; return f ? new File(f) : null; },
});
// The item's FootageSource: one live object per FootageItem, as in After Effects (#813).
function FootageSource(item) { this.__item = item; }
FootageSource.prototype = {
  constructor: FootageSource,
  __info: function () { return this.__item.__info(); },
  get isStill() { return !!this.__info().isStill; },
  get color() { return this.__info().color; },
  get file() { var i = this.__info(); return i.kind !== "solid" && i.file ? new File(i.file) : null; },
  get missingFootagePath() { var i = this.__info(); return i.footageMissing ? i.file : ""; },
  get loop() { return this.__info().loop; },
  // Interpret Footage ▸ Loop: how many times the footage plays in a row.
  set loop(v) {
    v = __num(v, "loop");
    if (!Number.isFinite(v) || v < 1) throw __err("loop must be 1 or more");
    __call("file.interpretFootage", { items: [this.__item.__id], loop: v });
  },
  get hasAlpha() { return false; },
  get nativeFrameRate() { return this.__info().nativeFrameRate || 0; },
  get displayFrameRate() { return this.__info().frameRate; },
  // Interpret Footage ▸ Conform to frame rate; 0 uses the file's own rate.
  get conformFrameRate() { return this.__info().conformFrameRate || 0; },
  set conformFrameRate(v) {
    v = __num(v, "conformFrameRate");
    if (v < 0) throw __err("conformFrameRate must be 0 or a frame rate");
    __call("file.interpretFootage", { items: [this.__item.__id], frameRate: v === 0 ? "file" : v });
  },
  toString: function () { return this.__info().kind === "solid" ? "[object SolidSource]" : "[object FileSource]"; },
};
// After Effects' source classes: `source instanceof SolidSource` tells a solid from a file.
function FileSource() {}
function SolidSource() {}
function PlaceholderSource() {}
[[FileSource, function (k) { return k !== "solid" && k !== "placeholder"; }], [SolidSource, function (k) { return k === "solid"; }],
  [PlaceholderSource, function (k) { return k === "placeholder"; }]].forEach(function (c) {
  Object.defineProperty(c[0], Symbol.hasInstance, { value: function (o) { return o instanceof FootageSource && c[1](o.__info().kind); } });
});
Object.defineProperty(FootageItem.prototype, "mainSource", {
  get: function () {
    if (!this.__mainSource) Object.defineProperty(this, "__mainSource", { value: new FootageSource(this) });
    return this.__mainSource;
  },
});
// replace() swaps in one file, even a numbered still (replaceWithSequence brings a run), as in After Effects.
FootageItem.prototype.replace = function (f) { __call("file.replaceFootage", { item: this.__id, path: __str(f), sequence: false }); };
FootageItem.prototype.replaceWithSequence = function (f, forceAlphabetical) {
  __call("file.replaceFootage", { item: this.__id, path: __str(f), sequence: true, alphabetical: !!forceAlphabetical });
};
// Proxies (footage and comps). A numbered still brings its sequence, so the two setters agree.
AVItem.prototype.setProxy = function (f) { __call("file.setProxy", { item: this.__id, path: __str(f) }); };
AVItem.prototype.setProxyWithSequence = function (f) { __call("file.setProxy", { item: this.__id, path: __str(f) }); };
AVItem.prototype.setProxyToNone = function () { __call("file.setProxyNone", { item: this.__id }); };
FootageItem.prototype.replaceWithSolid = function (color, name, w, h) {
  __call("file.replaceWithSolid", { item: this.__id, color: [color[0], color[1], color[2]], width: typeof w === "number" ? Math.round(w) : w, height: typeof h === "number" ? Math.round(h) : h });
  if (name !== undefined) this.name = name;
};
FootageItem.prototype.openInViewer = function () { return null; };

function FolderItem(id) {
  this.__id = id;
  this.__kind = "FolderItem";
}
FolderItem.prototype = Object.create(Item.prototype);
FolderItem.prototype.constructor = FolderItem;
(function () {
  var P = FolderItem.prototype;
  P.__info = function () {
    if (this.__id === 0) return { id: 0, name: "Root", typeName: "Folder", comment: "", label: 0, parent: null, selected: false, usedIn: [], children: [] };
    return __get("item", { id: this.__id });
  };
  Object.defineProperty(P, "items", { get: function () { return new ItemCollection(this.__id); } });
  Object.defineProperty(P, "numItems", { get: function () { return new ItemCollection(this.__id).length; } });
  Object.defineProperty(P, "parentFolder", {
    get: function () { return this.__id === 0 ? null : __item(this.__info().parent); },
    set: function (f) { __call("project.move", { items: [this.__id], folder: f?.__id ? f.__id : null }); },
  });
  P.item = function (i) {
    var v = new ItemCollection(this.__id).__at(__num(i, "index"));
    if (v === undefined) throw __err("item index " + i + " is out of range");
    return v;
  };
})();

// ------------------------------------------------------------------ render queue

function OutputModule(rq, n) {
  this.__rq = rq;
  this.__n = n;
}
OutputModule.prototype = {
  constructor: OutputModule,
  __info: function () { return this.__rq.__info(); },
  get name() { var i = this.__info(); return this.__n === 1 ? i.outputModuleSummary : i.extraOutputs[this.__n - 2].summary; },
  get file() {
    var i = this.__info();
    var p = this.__n === 1 ? i.outputPath : i.extraOutputs[this.__n - 2].outputPath;
    return p ? new File(p) : null;
  },
  set file(f) { __call("renderQueue.setOutput", { item: this.__rq.__id, module: this.__n, path: __str(f) }); },
  get templates() { return ["H.264", "ProRes", "PNG Sequence", "JPEG Sequence", "TIFF Sequence", "OpenEXR Sequence", "GIF"]; },
  applyTemplate: function (name) {
    var n = String(name).toLowerCase();
    var f = n.indexOf("prores") >= 0 ? "prores" : n.indexOf("png") >= 0 || n.indexOf("lossless") >= 0 ? "png" : n.indexOf("jpeg") >= 0 || n.indexOf("jpg") >= 0 ? "jpeg"
      : n.indexOf("tiff") >= 0 ? "tiff" : n.indexOf("exr") >= 0 ? "exr" : n.indexOf("gif") >= 0 ? "gif" : n.indexOf("264") >= 0 ? "h264" : null;
    if (!f) throw __err("Unknown output module template \"" + name + "\"");
    __call("renderQueue.setOutputModule", { item: this.__rq.__id, module: this.__n, format: f });
  },
  remove: function () { throw __err("removing output modules is not supported"); },
  toString: function () { return "[object OutputModule]"; },
};

var __rqStatus = { "Unqueued": 3014, "Queued": 3015, "Needs Output": 3013, "Rendering": 3016, "Done": 3019, "User Stopped": 3017, "Failed": 3018 };

function RenderQueueItem(id) { this.__id = id; }
RenderQueueItem.prototype = {
  constructor: RenderQueueItem,
  __info: function () {
    var l = __call("renderQueue.list", {}).items;
    for (const elem of l) if (elem.id === this.__id) return elem;
    throw __err("the render queue item no longer exists");
  },
  get comp() { return __item(this.__info().comp); },
  get status() {
    var s = this.__info().statusLabel;
    for (var k in __rqStatus) if (s.indexOf(k) === 0) return __rqStatus[k];
    return RQItemStatus.QUEUED;
  },
  get render() { return this.__info().render; },
  set render(v) { __call("renderQueue.setRender", { item: this.__id, render: !!v }); },
  get numOutputModules() { return this.__info().outputModules; },
  get outputModules() {
    var n = this.numOutputModules, out = [];
    for (var i = 1; i <= n; i++) out.push(new OutputModule(this, i));
    return out;
  },
  outputModule: function (i) {
    if (i < 1 || i > this.numOutputModules) throw __err("output module index " + i + " is out of range");
    return new OutputModule(this, i);
  },
  get timeSpanStart() { var s = this.__info().settings; return s.start !== undefined ? s.start : 0; },
  set timeSpanStart(v) { __call("renderQueue.setRenderSettings", { item: this.__id, timeSpan: "custom", start: __num(v), end: __num(v) + this.timeSpanDuration }); },
  get timeSpanDuration() { var s = this.__info().settings; return s.end !== undefined && s.start !== undefined ? s.end - s.start : this.comp.duration; },
  set timeSpanDuration(v) { var s = this.timeSpanStart; __call("renderQueue.setRenderSettings", { item: this.__id, timeSpan: "custom", start: s, end: s + __num(v) }); },
  get elapsedSeconds() { return this.__info().render_time || 0; },
  get startTime() { var s = this.__info().started; return s ? new Date(s * 1000) : null; },
  get logType() { return LogType.ERRORS_ONLY; },
  set logType(v) {},
  get skipFrames() { return 0; },
  outputModuleAdd: function () { __call("render.addOutputModule", { item: this.__id }); },
  remove: function () { __call("renderQueue.remove", { item: this.__id }); },
  duplicate: function () {
    var before = __call("renderQueue.list", {}).items.map(function (i) { return i.id; });
    __call("renderQueue.duplicate", { item: this.__id });
    var after = __call("renderQueue.list", {}).items;
    for (const elem of after) if (before.indexOf(elem.id) < 0) return new RenderQueueItem(elem.id);
    return null;
  },
  applyTemplate: function () {},
  getSettings: function () { return this.__info().settings; },
  setSettings: function (o) { __call("renderQueue.setRenderSettings", Object.assign({ item: this.__id }, o)); },
  toString: function () { return "[object RenderQueueItem]"; },
};

function RQItemCollection() { return new Proxy(this, __coll); }
RQItemCollection.prototype = {
  constructor: RQItemCollection,
  __list: function () { return __call("renderQueue.list", {}).items; },
  get length() { return this.__list().length; },
  __at: function (i) { var l = this.__list(); return i >= 1 && i <= l.length ? new RenderQueueItem(l[i - 1].id) : undefined; },
  add: function (comp) {
    if (!(comp instanceof CompItem)) throw __err("add(): expected a CompItem");
    __call("renderQueue.add", { comp: comp.__id });
    var l = this.__list();
    return new RenderQueueItem(l[l.length - 1].id);
  },
  toString: function () { return "[object RQItemCollection]"; },
};

function RenderQueue() {}
RenderQueue.prototype = {
  constructor: RenderQueue,
  get items() { return new RQItemCollection(); },
  get numItems() { return new RQItemCollection().length; },
  get rendering() { return !!__call("renderQueue.list", {}).rendering; },
  get canQueueInAME() { return false; },
  get queueNotify() { return false; },
  set queueNotify(v) {},
  item: function (i) {
    var v = new RQItemCollection().__at(__num(i, "index"));
    if (v === undefined) throw __err("render queue index " + i + " is out of range");
    return v;
  },
  render: function () { __call("renderQueue.render", { wait: true }); },
  stopRendering: function () { __call("renderQueue.stop", {}); },
  pauseRendering: function () {},
  showWindow: function () {},
  queueInAME: function () { throw __err("Adobe Media Encoder is not available: render with app.project.renderQueue.render()"); },
  toString: function () { return "[object RenderQueue]"; },
};

// ------------------------------------------------------------------ project and app

function ImportOptions(file) {
  if (!(this instanceof ImportOptions)) return new ImportOptions(file);
  this.file = file || null;
  this.importAs = ImportAsType.FOOTAGE;
  this.sequence = false;
  this.forceAlphabetical = false;
  this.rangeStart = 0;
  this.rangeEnd = 0;
}
ImportOptions.prototype.canImportAs = function (t) {
  if (t === ImportAsType.FOOTAGE) return true;
  return (t === ImportAsType.COMP || t === ImportAsType.COMP_CROPPED_LAYERS) &&
    /\.(psd|psb|pdf|ai|eps)$/i.test(__str(this.file));
};

function Project() {}
Project.prototype = {
  constructor: Project,
  __info: function () { return __get("project"); },
  get items() { return new ItemCollection(0); },
  get numItems() { return __get("items").count; },
  get rootFolder() { return __item(0); },
  get activeItem() { return __item(this.__info().active); },
  get selection() { return this.__info().selection.map(__item); },
  get file() { var p = this.__info().path; return p ? new File(p) : null; },
  get dirty() { return this.__info().dirty; },
  get renderQueue() { return new RenderQueue(); },
  get bitsPerChannel() { return this.__info().bitsPerChannel; },
  set bitsPerChannel(v) { __call("file.projectSettings", { bitDepth: __num(v) }); },
  get linearBlending() { return this.__info().linearBlending; },
  set linearBlending(v) { __call("file.projectSettings", { blendLinear: !!v }); },
  get linearizeWorkingSpace() { return this.__info().linearizeWorkingSpace; },
  set linearizeWorkingSpace(v) { __call("file.projectSettings", { linearize: !!v }); },
  get workingSpace() { return this.__info().workingSpace; },
  set workingSpace(v) { __call("file.projectSettings", { workingSpace: String(v) || "none" }); },
  get workingGamma() { return this.__info().workingGamma; },
  set workingGamma(v) { __call("file.projectSettings", { workingGamma: __num(v) }); },
  get timeDisplayType() { return this.__info().timeDisplayFrames ? TimeDisplayType.FRAMES : TimeDisplayType.TIMECODE; },
  set timeDisplayType(v) { __call("file.projectSettings", { timeDisplay: v === TimeDisplayType.FRAMES ? "frames" : "timecode" }); },
  get framesCountType() { return this.__info().displayStartFrame === 1 ? FramesCountType.FC_START_1 : FramesCountType.FC_START_0; },
  set framesCountType(v) {
    if (v === FramesCountType.FC_TIMECODE_CONVERSION) throw __err("framesCountType: Timecode Conversion is not supported, use FC_START_0 or FC_START_1");
    if (v !== FramesCountType.FC_START_0 && v !== FramesCountType.FC_START_1) throw __err("Bad framesCountType value " + v);
    __call("file.projectSettings", { frameStart: v === FramesCountType.FC_START_1 ? 1 : 0 });
  },
  get displayStartFrame() { return this.__info().displayStartFrame; },
  set displayStartFrame(v) { __call("file.projectSettings", { frameStart: __num(v) }); },
  get expressionEngine() { return "javascript-1.0"; },
  set expressionEngine(v) {},
  item: function (i) {
    var v = new ItemCollection(0).__at(__num(i, "index"));
    if (v === undefined) throw __err("item index " + i + " is out of range 1.." + this.numItems);
    return v;
  },
  itemByID: function (id) {
    try { return __item(__num(id)); } catch (e) { return null; }
  },
  layerByID: function () { return null; },
  save: function (file) {
    if (file) __call("file.saveAs", { path: __str(file) });
    else __call("file.save", {});
    return true;
  },
  saveAs: function (file) { return this.save(file); },
  saveWithDialog: function () { if (this.file) return this.save(); return false; },
  close: function (opt) {
    if (opt === CloseOptions.SAVE_CHANGES && this.file) this.save();
    __call("file.newProject", {});
    return true;
  },
  importFile: function (opts) {
    var f = opts instanceof ImportOptions ? opts.file : opts;
    if (!f) throw __err("importFile(): no file");
    var args = { paths: [__str(f)] };
    // After Effects imports just the picked file unless ImportOptions.sequence is set.
    if (opts instanceof ImportOptions) {
      args.sequence = !!opts.sequence;
      switch (opts.importAs) {
        case ImportAsType.FOOTAGE: args.importAs = "footage"; break;
        case ImportAsType.COMP: args.importAs = "composition"; break;
        case ImportAsType.COMP_CROPPED_LAYERS: args.importAs = "compositionLayerSizes"; break;
        default: throw __err("importFile(): unsupported ImportOptions.importAs value " + opts.importAs);
      }
    }
    var r = __call("file.import", args);
    if (r.errors?.length) throw __err(r.errors.join("; "));
    // Composition imports create several footage items, but callers need the comp.
    return __item(r.comps?.length ? r.comps[0] : r.items[0]);
  },
  importFileWithDialog: function () { return null; },
  importPlaceholder: function (name, w, h, rate, dur) {
    var r = __call("file.importPlaceholder", { name: String(name), width: typeof w === "number" ? Math.round(w) : w, height: typeof h === "number" ? Math.round(h) : h, frameRate: rate, duration: dur });
    var id = r && typeof r === "object" ? (r.item || r.id) : r;
    return __item(id);
  },
  consolidateFootage: function () { return __call("file.consolidateFootage", {}); },
  removeUnusedFootage: function () { return __call("file.removeUnusedFootage", {}); },
  reduceProject: function (items) {
    __call("project.select", { items: items.map(function (i) { return i.__id; }) });
    return __call("file.reduceProject", {});
  },
  autoFixExpressions: function () {},
  showWindow: function () {},
  toString: function () { return "[object Project]"; },
};

var __tasks = {};
var app = {
  get project() { return new Project(); },
  get version() { return __get("app").version; },
  get buildName() { return __get("app").buildName; },
  get buildNumber() { return 0; },
  get isWatchFolder() { return false; },
  get isRenderEngine() { return false; },
  get isoLanguage() { return "en_US"; },
  get language() { return 0; },
  get memoryInUse() { return 0; },
  get effects() { return __get("effects").map(function (e) { return { displayName: e.name, matchName: e.matchName, category: e.category, version: "1.0" }; }); },
  get activeViewer() { return null; },
  get availableGPUAccelTypes() { return []; },
  exitAfterLaunchAndEval: false,
  exitCode: 0,
  saveProjectOnCrash: true,
  onError: null,
  // Kept in the settings folder, so they last between runs (`script.settings.*`).
  settings: {
    haveSetting: function (sec, key) { return __call("script.settings.get", { section: String(sec), key: String(key) }).have; },
    getSetting: function (sec, key) { return __call("script.settings.get", { section: String(sec), key: String(key) }).value; },
    saveSetting: function (sec, key, v) { __call("script.settings.save", { section: String(sec), key: String(key), value: String(v) }); },
  },
  preferences: {
    havePref: function () { return false; },
    getPrefAsString: function () { return ""; },
    getPrefAsLong: function () { return 0; },
    getPrefAsBool: function () { return false; },
    getPrefAsFloat: function () { return 0; },
    savePrefAsString: function () {},
    savePrefAsLong: function () {},
    savePrefAsBool: function () {},
    savePrefAsFloat: function () {},
    reload: function () {},
    saveToDisk: function () {},
  },
  newProject: function () { __call("file.newProject", {}); return new Project(); },
  open: function (file) {
    if (!file) return null;
    __call("file.open", { path: __str(file) });
    return new Project();
  },
  quit: function () {},
  beginUndoGroup: function (name) { __undo("begin", name === undefined ? "Script" : String(name)); },
  endUndoGroup: function () { __undo("end", ""); },
  beginSuppressDialogs: function () {},
  endSuppressDialogs: function () {},
  purge: function () { __call("edit.purge", { what: "all", wait: true }); },
  findMenuCommandId: function (name) {
    // Well-known After Effects ids must not shift when EffectCraft registers a command.
    if (String(name) === "Undo") return 16;
    return __get("menuCommandId", { name: String(name) });
  },
  executeCommand: function (id) {
    if (id === 16) return __call("edit.undo", {});
    var cmd = typeof id === "number" ? __get("commandAt", { index: id }) : String(id);
    if (!cmd) throw __err("Unknown command id " + id);
    return __call(cmd, {});
  },
  scheduleTask: function (code, delay, repeat) { return __task("schedule", String(code), Number(delay), !!repeat); },
  cancelTask: function (id) { __task("cancel", id); },
  setMemoryUsageLimits: function () {},
  setMultiFrameRenderingConfig: function () {},
  setSavePreferencesOnQuit: function () {},
  activate: function () {},
  watchFolder: function () { throw __err("watch folders are not supported"); },
  pauseWatchFolder: function () {},
  endWatchFolder: function () {},
  parseSwatchFile: function () { throw __err("parseSwatchFile is not supported"); },
  // EffectCraft: run any engine command by id with parameters (see `command.list`).
  run: function (id, params) { return __call(String(id), params || {}); },
  toString: function () { return "[object Application]"; },
};

// The completion value of a script, as JSON text for the host.
function __result(v) {
  if (v === undefined) return undefined;
  if (v === null || typeof v === "number" || typeof v === "boolean" || typeof v === "string") return JSON.stringify(v);
  if (v instanceof Layer || v instanceof Item || v instanceof PropertyBase || v instanceof Project || v instanceof TextDocument) {
    var d = { type: v.toString() };
    try { d.name = v.name; } catch (e) {}
    if (v instanceof TextDocument) d.text = v.text;
    return JSON.stringify(d);
  }
  try {
    var s = JSON.stringify(v);
    return s === undefined ? JSON.stringify(String(v)) : s;
  } catch (e) {
    return JSON.stringify(String(v));
  }
}

// `Object.prototype.toString` names the class, as in After Effects (`[object CompItem]`, `[object File]`):
// scripts test types that way.
(function () {
  var classes = { File: File, Folder: Folder, Socket: Socket, KeyframeEase: KeyframeEase, Shape: Shape, MarkerValue: MarkerValue,
    TextDocument: TextDocument, PropertyGroup: PropertyGroup, MaskPropertyGroup: MaskPropertyGroup, Property: Property,
    AVLayer: AVLayer, TextLayer: TextLayer, ShapeLayer: ShapeLayer, CameraLayer: CameraLayer, LightLayer: LightLayer,
    LayerCollection: LayerCollection, ItemCollection: ItemCollection, CompItem: CompItem, FootageItem: FootageItem,
    FileSource: FileSource, SolidSource: SolidSource, PlaceholderSource: PlaceholderSource, FolderItem: FolderItem,
    OutputModule: OutputModule, RenderQueueItem: RenderQueueItem, RQItemCollection: RQItemCollection,
    RenderQueue: RenderQueue, ImportOptions: ImportOptions, Project: Project, BridgeTalk: BridgeTalk };
  for (var k in classes) Object.defineProperty(classes[k].prototype, Symbol.toStringTag, { value: k, configurable: true });
  // A marker property is a Property in After Effects.
  Object.defineProperty(MarkerProperty.prototype, Symbol.toStringTag, { value: "Property", configurable: true });
  Object.defineProperty(app, Symbol.toStringTag, { value: "Application", configurable: true });
})();
