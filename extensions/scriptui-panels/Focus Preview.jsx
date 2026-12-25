// Focus Preview, an optional EffectCraft ScriptUI extension. MIT OR Apache-2.0.
// The panel uses the same viewer commands as the Resolution menu and region tool.
(function focusPreview(host) {
  function bounds(comp, padding) {
    var text = padding.text.trim();
    if (!/^\d+$/.test(text) || Number(text) > 4096) {
      throw Error("Use 0–4096 px of padding.");
    }
    var margin = Number(text);
    var layers = comp.selectedLayers;
    if (!layers.length) throw Error("Select 2D layers first.");
    var left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
    var time = comp.time, depthLimit = comp.numLayers;
    layers.forEach(function (layer) {
      if (!(layer instanceof AVLayer) || layer.nullLayer || layer.adjustmentLayer) {
        throw Error("Select 2D artwork only.");
      }
      var depth = 0;
      for (var item = layer; item; item = item.parent) {
        if (++depth > depthLimit) throw Error("Check the layer hierarchy.");
        if (item.threeDLayer) throw Error("Use 2D layers and parents.");
      }
      var r = layer.sourceRectAtTime(time, true);
      if (!(r.width > 0 && r.height > 0)) throw Error("A layer has empty bounds.");
      var x = r.left, y = r.top, w = r.width, h = r.height;
      // All four corners matter for rotation, negative scales and parent transforms.
      [[x, y], [x + w, y], [x + w, y + h], [x, y + h]].forEach(function (corner) {
        var p = layer.sourcePointToComp(corner);
        if (!Number.isFinite(p[0]) || !Number.isFinite(p[1])) throw Error("Invalid layer bounds.");
        left = Math.min(left, p[0]);
        top = Math.min(top, p[1]);
        right = Math.max(right, p[0]);
        bottom = Math.max(bottom, p[1]);
      });
    });
    if (Math.max(left, 0) >= Math.min(right, comp.width) ||
        Math.max(top, 0) >= Math.min(bottom, comp.height)) {
      throw Error("Selection is outside the frame.");
    }
    var x = Math.max(0, Math.floor(left) - margin);
    var y = Math.max(0, Math.floor(top) - margin);
    var width = Math.min(comp.width, Math.ceil(right) + margin) - x;
    var height = Math.min(comp.height, Math.ceil(bottom) + margin) - y;
    return [x, y, width, height];
  }

  function limit(comp, edge) {
    // Use the finest whole divisor that fits. The viewer rounds both axes to
    // the nearest pixel, so 3841 px still fits 960 px at quarter resolution.
    var width = comp.width, height = comp.height;
    for (var factor = 1; factor <= 40; factor++) {
      var scale = 1 / factor;
      if (Math.round(Math.max(width, height) * scale) > edge) continue;
      app.run("view.res.custom", {factor: factor});
      var w = Math.max(1, Math.round(width * scale));
      var h = Math.max(1, Math.round(height * scale));
      return "Preview   " + w + " × " + h + " px";
    }
    throw Error("Choose a larger preview size.");
  }

  var ui = host instanceof Panel ? host : new Window("palette", "Focus Preview");
  ui.orientation = "column";
  ui.alignChildren = ["fill", "top"];
  ui.margins = 10;
  ui.spacing = 8;
  function section(title) {
    var group = ui.add("panel");
    group.orientation = "column";
    group.alignChildren = ["fill", "top"];
    group.spacing = 6;
    group.margins = 8;
    group.add("statictext", undefined, title);
    return group;
  }

  function button(parent, title, name, run) {
    var b = parent.add("button", undefined, title, {name: name});
    b.onClick = function () {
      try {
        var comp = app.project.activeItem;
        if (!(comp instanceof CompItem)) throw Error("Open a composition first.");
        status.text = run(comp);
      } catch (error) {
        status.text = String(error.message || error);
      }
    };
    return b;
  }

  var region = section("Region of interest");
  var row = region.add("group");
  row.add("statictext", undefined, "Padding (px)");
  var padding = row.add("edittext", undefined, "96", {name: "padding"});
  padding.characters = 6;
  padding.helpTip = "Padding (px) around the selection, from 0 to 4096.";
  button(region, "Focus on selection", "focus", function (comp) {
    var rect = bounds(comp, padding);
    app.run("view.setRegionOfInterest", {rect: rect});
    return "Region   " + rect[2] + " × " + rect[3] + " px";
  });
  button(region, "Show whole frame", "clear", function () {
    app.run("view.setRegionOfInterest", {rect: null});
    return "Showing the whole frame.";
  });

  var quality = section("Viewer resolution");
  quality.add("statictext", undefined, "Saved with the composition");
  var limits = quality.add("group");
  button(limits, "960 px max", "small", function (comp) { return limit(comp, 960); }).preferredSize = [103, 25];
  button(limits, "1920 px max", "large", function (comp) { return limit(comp, 1920); }).preferredSize = [103, 25];
  var reset = quality.add("group");
  button(reset, "Auto", "auto", function () { return "Resolution   " + app.run("view.res.auto", {}).resolution; }).preferredSize = [103, 25];
  button(reset, "Full", "full", function () { return "Resolution   " + app.run("view.res.full", {}).resolution; }).preferredSize = [103, 25];
  var status = ui.add("statictext", undefined, "Select 2D layers to focus.", {name: "status"});
  status.characters = 34;
  if (ui instanceof Window) ui.show();
  else ui.layout.layout(true);
})(this);
