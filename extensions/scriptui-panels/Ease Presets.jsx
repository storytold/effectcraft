// Ease Presets: easing curves kept by name and applied to the sides of selected keyframes.
//
// A ScriptUI panel that ships with EffectCraft as an optional extension (Window ▸ Ease
// Presets.jsx). It uses only After Effects' documented scripting API: comp.selectedProperties,
// Property.selectedKeys, keyInTemporalEase / keyOutTemporalEase, setTemporalEaseAtKey with
// KeyframeEase, setInterpolationTypeAtKey, app.settings and ScriptUI. Original work by the
// EffectCraft contributors, MIT OR Apache-2.0.
//
// A curve is the out side of a segment's first key and the in side of its second, in the
// Keyframe Velocity dialog's terms: influence in percent of the segment, and speed relative to the
// segment's average speed (1 = as fast as a straight line, 0 = at rest). Applied to a segment, the
// speeds are scaled to it: per dimension, along the motion path for spatial properties, or as
// overall progress for shapes.
//
// Applied to selected keyframes, In eases each key's incoming side with the curve's in side, Out
// its outgoing side with the curve's out side, Both does both: a side is eased when it has a
// neighbouring key (selected or not; the neighbour isn't changed), its speeds scaled to the
// segment on that side. So a selected pair gets the whole curve, and a single key works too.
// Roving keys are skipped: they pass speed straight through (their sides stay linear), so an ease
// set on them wouldn't play.
// The built-in Linear preset uses Linear interpolation, including on unused endpoint sides
// so a fully linear key has a diamond icon; the other presets use Bezier.
//
// User presets are kept with app.settings (section "Ease Presets", key "userPresets") as JSON:
// {"version": 1, "presets": [{"name": …, "curve": {"outInfluence", "outSpeed", "inInfluence",
// "inSpeed"}}]}.

(function easePresets(thisObj) {
  var SECTION = "Ease Presets";
  var KEY = "userPresets";
  var MAX_NAME = 64;
  var MIN_INFLUENCE = 0.1;
  var MAX_SPEED = 100;
  var LINEAR = KeyframeInterpolationType.LINEAR;
  var BEZIER = KeyframeInterpolationType.BEZIER;
  var HOLD = KeyframeInterpolationType.HOLD;

  function curve(outInfluence, outSpeed, inInfluence, inSpeed) {
    return { outInfluence: outInfluence, outSpeed: outSpeed, inInfluence: inInfluence, inSpeed: inSpeed };
  }

  // Our own presets. "Accelerate" starts slowly, "Decelerate" settles slowly.
  var BUILT_IN = [
    { name: "Linear", curve: curve(100 / 3, 1, 100 / 3, 1) },
    { name: "Smooth", curve: curve(40, 0.25, 40, 0.25) },
    { name: "Ease In-Out Soft", curve: curve(25, 0, 25, 0) },
    { name: "Ease In-Out", curve: curve(50, 0, 50, 0) },
    { name: "Ease In-Out Strong", curve: curve(75, 0, 75, 0) },
    { name: "Accelerate", curve: curve(50, 0, 20, 1.5) },
    { name: "Accelerate Strong", curve: curve(80, 0, 15, 2.5) },
    { name: "Decelerate", curve: curve(20, 1.5, 50, 0) },
    { name: "Decelerate Strong", curve: curve(15, 2.5, 80, 0) },
    { name: "Expo In-Out", curve: curve(88, 0, 88, 0) },
    { name: "Expo Accelerate", curve: curve(75, 0, 12, 7) },
    { name: "Expo Decelerate", curve: curve(12, 7, 75, 0) }
  ];

  // ------------------------------------------------------------------ presets

  function finite(v) {
    return typeof v === "number" && isFinite(v);
  }

  // The curve with influences in 0.1–100 % and speeds within ±100; null when a number is missing.
  function sanitized(c) {
    if (!c || !finite(c.outInfluence) || !finite(c.outSpeed) || !finite(c.inInfluence) || !finite(c.inSpeed)) return null;
    var inf = function (v) { return Math.min(100, Math.max(MIN_INFLUENCE, v)); };
    var speed = function (v) { return Math.min(MAX_SPEED, Math.max(-MAX_SPEED, v)); };
    return curve(inf(c.outInfluence), speed(c.outSpeed), inf(c.inInfluence), speed(c.inSpeed));
  }

  function cleanName(name) {
    var n = String(name === undefined || name === null ? "" : name).replace(/^\s+|\s+$/g, "");
    return n.length > 0 && n.length <= MAX_NAME ? n : null;
  }

  function same(a, b) {
    return a.toLowerCase() === b.toLowerCase();
  }

  function find(list, name) {
    for (var i = 0; i < list.length; i++) if (same(list[i].name, name)) return i;
    return -1;
  }

  // User presets; entries that don't parse, have no usable name or repeat a name are skipped.
  function loadUser() {
    var out = [];
    if (!app.settings.haveSetting(SECTION, KEY)) return out;
    var doc;
    try {
      doc = JSON.parse(app.settings.getSetting(SECTION, KEY));
    } catch (e) {
      return out;
    }
    var list = doc && doc.presets instanceof Array ? doc.presets : [];
    // Names taken so far, by lower case: looking each one up in the list made loading quadratic.
    var taken = {};
    for (var b = 0; b < BUILT_IN.length; b++) taken["k" + BUILT_IN[b].name.toLowerCase()] = true;
    for (var i = 0; i < list.length; i++) {
      var name = cleanName(list[i] && list[i].name);
      var c = sanitized(list[i] && list[i].curve);
      if (!name || !c || taken["k" + name.toLowerCase()]) continue;
      taken["k" + name.toLowerCase()] = true;
      out.push({ name: name, curve: c });
    }
    return out;
  }

  function saveUser(list) {
    app.settings.saveSetting(SECTION, KEY, JSON.stringify({ version: 1, presets: list }));
  }

  // ------------------------------------------------------------------ keyframes

  // Selected properties of the active comp whose keys can ease: {prop, keys} (their selected keys).
  function selectedKeyed() {
    var comp = app.project.activeItem;
    var out = [];
    if (!(comp instanceof CompItem)) return out;
    var props = comp.selectedProperties;
    for (var i = 0; i < props.length; i++) {
      var p = props[i];
      if (p.propertyType !== PropertyType.PROPERTY || p.numKeys < 2 || !p.isInterpolationTypeValid(BEZIER)) continue;
      var keys = p.selectedKeys;
      if (keys.length) out.push({ prop: p, keys: keys });
    }
    return out;
  }

  // Pairs of neighbouring selected keyframes: {prop, key} (the earlier key's index), by property.
  function selectedPairs() {
    var keyed = selectedKeyed(), out = [];
    for (var i = 0; i < keyed.length; i++) {
      var keys = keyed[i].keys;
      for (var k = 0; k + 1 < keys.length; k++) if (keys[k + 1] === keys[k] + 1) out.push({ prop: keyed[i].prop, key: keys[k] });
    }
    return out;
  }

  // Length of the motion path from `a` to `b` with the tangents of their keys.
  function pathLength(a, outTangent, inTangent, b) {
    var p = [], n = Math.max(a.length, b.length), len = 0, prev = null;
    for (var d = 0; d < n; d++) p.push([a[d] || 0, (a[d] || 0) + (outTangent[d] || 0), (b[d] || 0) + (inTangent[d] || 0), b[d] || 0]);
    for (var s = 0; s <= 128; s++) {
      var t = s / 128, u = 1 - t, pt = [];
      for (var e = 0; e < n; e++) pt.push(u * u * u * p[e][0] + 3 * u * u * t * p[e][1] + 3 * u * t * t * p[e][2] + t * t * t * p[e][3]);
      if (prev) {
        var sq = 0;
        for (var f = 0; f < n; f++) sq += (pt[f] - prev[f]) * (pt[f] - prev[f]);
        len += Math.sqrt(sq);
      }
      prev = pt;
    }
    return len;
  }

  // The layer a property belongs to.
  function layerOf(p) {
    return p.propertyGroup(p.propertyDepth);
  }

  // Average speed of segment `a` → `a + 1` for each entry of its eases, in the units the eases use
  // (keyframe times move with the layer, so the duration is in the layer's time). Null when the
  // segment has no duration.
  function slopes(p, a) {
    var stretch = layerOf(p).stretch || 100;
    var dur = (p.keyTime(a + 1) - p.keyTime(a)) * 100 / stretch;
    if (!(dur > 0) || !isFinite(dur)) return null;
    var n = Math.max(1, p.keyOutTemporalEase(a).length);
    var v0 = p.keyValue(a), v1 = p.keyValue(a + 1), out = [];
    var vt = p.propertyValueType;
    if (vt === PropertyValueType.TwoD_SPATIAL || vt === PropertyValueType.ThreeD_SPATIAL) {
      var speed = pathLength(v0, p.keyOutSpatialTangent(a), p.keyInSpatialTangent(a + 1), v1) / dur;
      for (var i = 0; i < n; i++) out.push(speed);
    } else if (typeof v0 === "number" && typeof v1 === "number") {
      out.push((v1 - v0) / dur);
    } else if (v0 instanceof Array && v1 instanceof Array && v0.length === v1.length) {
      for (var d = 0; d < n; d++) out.push(((v1[d] || 0) - (v0[d] || 0)) / dur);
    } else {
      // Shapes and other values ease their overall progress.
      for (var j = 0; j < n; j++) out.push(1 / dur);
    }
    return out;
  }

  // Ease one side of key `k` with `eases`, leaving its other side as it plays (auto-Bezier and
  // linear sides keep their shape; a continuous key stops being continuous, its sides now differ).
  function easeSide(p, k, out, eases, interpolation) {
    var inType = p.keyInInterpolationType(k), outType = p.keyOutInterpolationType(k);
    var inEase = p.keyInTemporalEase(k), outEase = p.keyOutTemporalEase(k);
    if (p.keyTemporalContinuous(k)) p.setTemporalContinuousAtKey(k, false);
    if (out) {
      p.setTemporalEaseAtKey(k, inEase, eases);
      p.setInterpolationTypeAtKey(k, inType, interpolation);
    } else {
      p.setTemporalEaseAtKey(k, eases, outEase);
      p.setInterpolationTypeAtKey(k, interpolation, outType);
    }
  }

  // The eases of one side with `speed` (relative to the segment's average) and `influence`.
  function eases(s, speed, influence) {
    var out = [];
    for (var d = 0; d < s.length; d++) out.push(new KeyframeEase(speed * s[d], influence));
    return out;
  }

  // Ease the sides `mode` names ("In", "Out" or "Both") of every selected keyframe with `c`, in
  // one undo step: a side with a neighbouring key, scaled to the segment on that side. Returns
  // {eased, roving}: the number of keyframes eased, and of selected roving keyframes skipped.
  function applyCurve(c, mode, interpolation) {
    var keyed = selectedKeyed(), sides = [], keys = 0, roving = 0;
    var doIn = mode !== "Out", doOut = mode !== "In";
    // Every side and its eases first: the segments are measured before any key changes.
    for (var i = 0; i < keyed.length; i++) {
      var p = keyed[i].prop;
      for (var j = 0; j < keyed[i].keys.length; j++) {
        var k = keyed[i].keys[j], before = sides.length;
        if (p.keyRoving(k)) {
          roving++;
          continue;
        }
        var s = doIn && k > 1 ? slopes(p, k - 1) : null;
        if (s || (doIn && interpolation === LINEAR)) sides.push({ prop: p, key: k, out: false, eases: s ? eases(s, c.inSpeed, c.inInfluence) : p.keyInTemporalEase(k) });
        s = doOut && k < p.numKeys ? slopes(p, k) : null;
        if (s || (doOut && interpolation === LINEAR)) sides.push({ prop: p, key: k, out: true, eases: s ? eases(s, c.outSpeed, c.outInfluence) : p.keyOutTemporalEase(k) });
        if (sides.length > before) keys++;
      }
    }
    if (!sides.length) return { eased: 0, roving: roving };
    app.beginUndoGroup("Apply Ease Preset");
    try {
      for (var e = 0; e < sides.length; e++) easeSide(sides[e].prop, sides[e].key, sides[e].out, sides[e].eases, interpolation);
    } finally {
      app.endUndoGroup();
    }
    return { eased: keys, roving: roving };
  }

  // The curve between the first selected pair of keyframes (measured on the dimension that
  // changes most); null for holds and segments whose value doesn't change.
  function captureCurve() {
    var pairs = selectedPairs();
    if (!pairs.length) return null;
    var p = pairs[0].prop, a = pairs[0].key;
    if (p.keyOutInterpolationType(a) === HOLD) return null;
    var s = slopes(p, a);
    if (!s) return null;
    var d = 0;
    for (var i = 1; i < s.length; i++) if (Math.abs(s[i]) > Math.abs(s[d])) d = i;
    if (Math.abs(s[d]) < 1e-12) return null;
    var o = p.keyOutTemporalEase(a), n = p.keyInTemporalEase(a + 1);
    var oe = o[d] || o[0], ne = n[d] || n[0];
    if (!oe || !ne) return null;
    return sanitized(curve(oe.influence, oe.speed / s[d], ne.influence, ne.speed / s[d]));
  }

  // ------------------------------------------------------------------ panel

  // Presets on the left (in a frame with their Rename / Save / Delete buttons), the curve and
  // its controls on the right, the status line under both.
  var ui = thisObj instanceof Panel ? thisObj : new Window("palette", "Ease Presets", undefined, { resizeable: true });
  ui.orientation = "column";
  ui.alignChildren = ["fill", "top"];
  ui.spacing = 8;
  ui.margins = [10, 10, 10, 10];

  var user = loadUser();
  var working = BUILT_IN[0].curve;
  var refreshing = false;

  var body = ui.add("group");
  body.orientation = "row";
  body.alignChildren = ["fill", "fill"];
  body.spacing = 10;

  var presetBox = body.add("panel", undefined, "Presets");
  presetBox.orientation = "column";
  presetBox.alignChildren = ["fill", "top"];
  presetBox.spacing = 6;
  presetBox.margins = [8, 14, 8, 8];

  var list = presetBox.add("listbox", undefined, [], { name: "presets" });
  list.preferredSize = [200, 214];
  list.helpTip = "Click a preset to apply it to the selected keyframes";

  var nameField = presetBox.add("edittext", undefined, "", { name: "name" });
  nameField.helpTip = "Preset name: type one, then Save (or Rename the selected preset)";

  var edits = presetBox.add("group");
  edits.orientation = "row";
  edits.alignChildren = ["fill", "center"];
  edits.spacing = 4;
  function editButton(label, name, tip) {
    var b = edits.add("button", undefined, label, { name: name });
    b.preferredSize = [64, 24];
    b.helpTip = tip;
    return b;
  }
  var renameButton = editButton("Rename", "rename", "Rename the selected preset to the typed name");
  var saveButton = editButton("Save", "save", "Save the curve as a preset with the typed name");
  var deleteButton = editButton("Delete", "delete", "Delete the selected preset");

  var right = body.add("group");
  right.orientation = "column";
  right.alignChildren = ["fill", "top"];
  right.spacing = 6;

  // The working curve in the normalised value graph: keys at (0, 0) and (1, 1).
  var graph = right.add("group");
  graph.preferredSize = [248, 132];
  graph.onDraw = function () {
    var g = this.graphics, w = this.size.width, h = this.size.height;
    var lo = -0.35, hi = 1.35, m = 10;
    var at = function (x, v) { return [m + (w - 2 * m) * x, h - m - (h - 2 * m) * (v - lo) / (hi - lo)]; };
    var frame = g.newPen(g.PenType.SOLID_COLOR, [0.5, 0.5, 0.5, 0.6], 1);
    g.newPath();
    g.rectPath(0, 0, w, h);
    g.strokePath(frame);
    g.newPath();
    var a = at(0, 0), b = at(1, 0), c0 = at(0, 1), d = at(1, 1);
    g.moveTo(a[0], a[1]);
    g.lineTo(b[0], b[1]);
    g.moveTo(c0[0], c0[1]);
    g.lineTo(d[0], d[1]);
    g.strokePath(frame);
    // Handles: (out influence, out speed × out influence) and (1 − in influence, 1 − in speed × in influence).
    var oi = working.outInfluence / 100, ii = working.inInfluence / 100;
    var h1 = [oi, working.outSpeed * oi], h2 = [1 - ii, 1 - working.inSpeed * ii];
    var handles = g.newPen(g.PenType.SOLID_COLOR, [0.8, 0.8, 0.8, 1], 1);
    var p1 = at(h1[0], h1[1]), p2 = at(h2[0], h2[1]), k0 = at(0, 0), k1 = at(1, 1);
    g.newPath();
    g.moveTo(k0[0], k0[1]);
    g.lineTo(p1[0], p1[1]);
    g.moveTo(k1[0], k1[1]);
    g.lineTo(p2[0], p2[1]);
    g.strokePath(handles);
    var accent = g.newPen(g.PenType.SOLID_COLOR, [0.29, 0.56, 1, 1], 2);
    g.newPath();
    for (var s = 0; s <= 48; s++) {
      var t = s / 48, u = 1 - t;
      var x = 3 * u * u * t * h1[0] + 3 * u * t * t * h2[0] + t * t * t;
      var v = 3 * u * u * t * h1[1] + 3 * u * t * t * h2[1] + t * t * t;
      var q = at(x, v);
      if (s === 0) g.moveTo(q[0], q[1]);
      else g.lineTo(q[0], q[1]);
    }
    g.strokePath(accent);
  };

  // A value as a slider with its number next to it (type any value in range into the number;
  // the slider covers the usual ones). `places`: decimals shown.
  var numbers = right.add("group");
  numbers.orientation = "column";
  numbers.alignChildren = ["fill", "center"];
  numbers.spacing = 2;
  function control(label, name, min, max, places, tip) {
    var row = numbers.add("group");
    row.orientation = "row";
    row.spacing = 6;
    var l = row.add("statictext", undefined, label);
    l.preferredSize = [78, 16];
    var s = row.add("slider", undefined, min, min, max, { name: name + "Slider" });
    s.preferredSize = [112, 20];
    s.helpTip = tip;
    var f = row.add("edittext", undefined, "", { name: name });
    f.characters = 4;
    f.helpTip = tip;
    s.onChanging = s.onChange = function () {
      f.text = round(s.value, places);
      onTyped();
    };
    return { field: f, slider: s, places: places };
  }
  var outInfluence = control("Out Influence", "outInfluence", MIN_INFLUENCE, 100, 1, "Out influence: how far into the segment the start's ease reaches (%)");
  var outSpeed = control("Out Speed", "outSpeed", 0, 10, 2, "Out speed, relative to the segment's average (0 = at rest, 1 = linear)");
  var inInfluence = control("In Influence", "inInfluence", MIN_INFLUENCE, 100, 1, "In influence: how far back into the segment the end's ease reaches (%)");
  var inSpeed = control("In Speed", "inSpeed", 0, 10, 2, "In speed, relative to the segment's average (0 = at rest, 1 = linear)");
  var CONTROLS = [outInfluence, outSpeed, inInfluence, inSpeed];

  // Which sides of each selected keyframe to ease: a segmented In / Out / Both switch (toggle
  // buttons side by side, exactly one pressed).
  var modeRow = right.add("group");
  modeRow.orientation = "row";
  modeRow.spacing = 6;
  var modeLabel = modeRow.add("statictext", undefined, "Ease");
  modeLabel.preferredSize = [78, 16];
  var modeSwitch = modeRow.add("group");
  modeSwitch.orientation = "row";
  modeSwitch.spacing = 0;
  var MODES = ["In", "Out", "Both"];
  var MODE_TIPS = ["Ease each selected keyframe's incoming side", "Ease each selected keyframe's outgoing side", "Ease both sides of each selected keyframe"];
  var mode = "Both";
  var modeButtons = [];
  function showMode() {
    for (var i = 0; i < modeButtons.length; i++) modeButtons[i].value = MODES[i] === mode;
  }
  for (var mi = 0; mi < MODES.length; mi++) {
    (function (m, tip) {
      var b = modeSwitch.add("iconbutton", undefined, undefined, { name: "mode" + m, style: "toolbutton", toggle: true });
      b.text = m;
      b.preferredSize = [54, 24];
      b.helpTip = tip;
      b.onClick = function () {
        mode = m;
        showMode();
      };
      modeButtons.push(b);
    })(MODES[mi], MODE_TIPS[mi]);
  }
  showMode();

  var actions = right.add("group");
  actions.orientation = "row";
  actions.alignChildren = ["fill", "center"];
  actions.spacing = 6;
  var applyButton = actions.add("button", undefined, "Apply", { name: "apply" });
  applyButton.preferredSize = [128, 26];
  applyButton.helpTip = "Ease the selected keyframes with the curve";
  ui.defaultElement = applyButton;
  var fromKeys = actions.add("button", undefined, "From Keys", { name: "fromKeys" });
  fromKeys.preferredSize = [114, 26];
  fromKeys.helpTip = "Read the curve between two selected neighbouring keyframes";

  var status = ui.add("statictext", undefined, "", { name: "status" });
  status.alignment = ["fill", "top"];

  function round(v, places) {
    var f = Math.pow(10, places);
    return String(Math.round(v * f) / f);
  }

  // A control's slider at `v`, held to the slider's range.
  function slide(ctl, v) {
    ctl.slider.value = Math.min(ctl.slider.maxvalue, Math.max(ctl.slider.minvalue, v));
  }

  function showCurve(c) {
    working = c;
    var values = [c.outInfluence, c.outSpeed, c.inInfluence, c.inSpeed];
    for (var i = 0; i < CONTROLS.length; i++) {
      CONTROLS[i].field.text = round(values[i], CONTROLS[i].places);
      slide(CONTROLS[i], values[i]);
    }
  }

  // The curve typed into the fields (null when one isn't a number).
  function typedCurve() {
    var v = [];
    for (var i = 0; i < CONTROLS.length; i++) v.push(parseFloat(CONTROLS[i].field.text));
    return sanitized(curve(v[0], v[1], v[2], v[3]));
  }

  function presets() {
    return BUILT_IN.concat(user);
  }

  // The user preset selected in the list (null for built-in ones and no selection).
  function selectedUser() {
    var item = list.selection;
    if (!item) return null;
    var i = find(user, item.text);
    return i < 0 ? null : user[i];
  }

  function refresh(select) {
    refreshing = true;
    list.removeAll();
    var all = presets();
    for (var i = 0; i < all.length; i++) list.add("item", all[i].name);
    if (select) {
      var j = find(all, select);
      if (j >= 0) list.selection = j;
    }
    refreshing = false;
  }

  function apply(c, what) {
    var m = mode;
    // Linear is an interpolation type too, so its keys get diamond icons. Edited speeds
    // make a custom Bezier curve even while Linear remains selected in the list.
    var interpolation = list.selection && list.selection.text === "Linear" && c.outSpeed === 1 && c.inSpeed === 1 ? LINEAR : BEZIER;
    var r = applyCurve(c, m, interpolation), n = r.eased;
    var side = m === "In" ? "before it" : m === "Out" ? "after it" : "next to it";
    var skipped = r.roving > 0 ? "skipped " + r.roving + " roving keyframe(s); turn off Roving to ease them" : "";
    if (n > 0) status.text = "Eased " + n + " keyframe(s) (" + m + ") with " + what + (skipped ? "; " + skipped : "");
    else status.text = skipped ? "Nothing eased: " + skipped : "Select keyframes with another keyframe " + side;
    return n;
  }

  list.onChange = function () {
    if (refreshing || !list.selection) return;
    var all = presets(), i = find(all, list.selection.text);
    if (i < 0) return;
    showCurve(all[i].curve);
    nameField.text = find(user, all[i].name) >= 0 ? all[i].name : "";
    apply(all[i].curve, "“" + all[i].name + "”");
  };

  // A typed number (or a moved slider) changes the working curve; the sliders follow the fields.
  var onTyped = function () {
    var c = typedCurve();
    if (!c) return;
    working = c;
    var values = [c.outInfluence, c.outSpeed, c.inInfluence, c.inSpeed];
    for (var i = 0; i < CONTROLS.length; i++) slide(CONTROLS[i], values[i]);
  };
  for (var ci = 0; ci < CONTROLS.length; ci++) CONTROLS[ci].field.onChange = onTyped;

  applyButton.onClick = function () {
    var c = typedCurve();
    if (!c) {
      status.text = "Type numbers for the influences and speeds";
      return;
    }
    showCurve(c);
    apply(c, "the curve");
  };

  fromKeys.onClick = function () {
    var c = captureCurve();
    if (!c) {
      status.text = "Select two neighbouring keyframes whose value changes";
      return;
    }
    showCurve(c);
    status.text = "Read the curve of the selected keyframes";
  };

  saveButton.onClick = function () {
    var name = cleanName(nameField.text), c = typedCurve();
    if (!name) {
      status.text = "Type a name for the preset first";
      return;
    }
    if (find(BUILT_IN, name) >= 0) {
      status.text = "“" + name + "” is a built-in preset; choose another name";
      return;
    }
    if (!c) {
      status.text = "Type numbers for the influences and speeds";
      return;
    }
    // Saving under an existing name replaces that preset.
    var i = find(user, name);
    if (i >= 0) user[i] = { name: name, curve: c };
    else user.push({ name: name, curve: c });
    saveUser(user);
    refresh(name);
    status.text = "Saved the ease preset “" + name + "”";
  };

  renameButton.onClick = function () {
    var p = selectedUser(), name = cleanName(nameField.text);
    if (!p) {
      status.text = "Select one of your own presets first";
      return;
    }
    if (!name) {
      status.text = "Type a new name for “" + p.name + "” first";
      return;
    }
    var other = find(user, name);
    if (find(BUILT_IN, name) >= 0 || (other >= 0 && user[other] !== p)) {
      status.text = "An ease preset named “" + name + "” exists";
      return;
    }
    p.name = name;
    saveUser(user);
    refresh(name);
    status.text = "Renamed to “" + name + "”";
  };

  deleteButton.onClick = function () {
    var p = selectedUser();
    if (!p) {
      status.text = "Select one of your own presets first";
      return;
    }
    user.splice(find(user, p.name), 1);
    saveUser(user);
    refresh(null);
    nameField.text = "";
    status.text = "Deleted “" + p.name + "”";
  };

  refresh(null);
  showCurve(working);
  status.text = "Select keyframes, then click a preset";
  if (ui instanceof Window) {
    ui.show();
  } else {
    ui.layout.layout(true);
  }
})(this);
