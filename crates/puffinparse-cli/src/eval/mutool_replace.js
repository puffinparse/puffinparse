// Replace values in a PDF's text layer: remove the original characters, write fakes in their place.
// Run by `puffinparse eval anonymize --mode replace` as: mutool run mutool_replace.js in.pdf out.pdf plan.json
//
// plan.json: {"pages": [{"page": 0, "items": [{"rect": [x0, y0, x1, y1], "x": 10, "y": 28,
//   "size": 10, "font": "Times-Roman", "color": [0, 0, 0], "width": 42, "text": "Laura"}]}]}
// Coordinates are PDF points with a top-left origin (as mutool's stext reports them); `x`/`y` is
// the first original character's baseline origin, `width` the original's width.
var inPath = scriptArgs[0], outPath = scriptArgs[1];
var plan = JSON.parse(read(scriptArgs[2]));
var doc = Document.openDocument(inPath).asPDF();
var fonts = {};
var done = 0;

function fontFor(name) {
  if (!fonts[name]) {
    var f = new Font(name);
    fonts[name] = { font: f, ref: doc.addSimpleFont(f, "Latin"), key: "FPU" + Object.keys(fonts).length };
  }
  return fonts[name];
}

function pdfString(s) {
  var out = "(";
  for (var i = 0; i < s.length; i++) {
    var c = s.charAt(i);
    if (c === "(" || c === ")" || c === "\\") out += "\\" + c;
    else out += c;
  }
  return out + ")";
}

function textWidth(f, text, size) {
  var w = 0;
  for (var i = 0; i < text.length; i++) w += f.advanceGlyph(f.encodeCharacter(text.charCodeAt(i)), 0);
  return w * size;
}

for (var p = 0; p < plan.pages.length; p++) {
  var entry = plan.pages[p];
  if (!entry.items.length) continue;
  var page = doc.loadPage(entry.page);
  var pageObj = page.getObject();
  // The page's transform maps PDF space (bottom-left origin, any MediaBox offset) to the
  // top-left device space stext reports; its inverse takes our coordinates back.
  var ctm = page.getTransform ? page.getTransform() : null;
  var bounds = page.getBounds();
  for (var i = 0; i < entry.items.length; i++) {
    var it = entry.items[i];
    var annot = page.createAnnotation("Redact");
    annot.setRect(it.rect);
  }
  // Remove only the text under the boxes: no black boxes, images and line art untouched.
  page.applyRedactions(false, 0, 0, 0);
  pageObj = page.getObject();
  var res = pageObj.get("Resources");
  if (!res || res.isNull()) { res = doc.newDictionary(); pageObj.put("Resources", res); }
  var fontDict = res.get("Font");
  if (!fontDict || fontDict.isNull()) { fontDict = doc.newDictionary(); res.put("Font", fontDict); }
  var ops = "q\n";
  if (ctm) {
    // Work in device space (top-left origin, y down): flip text back upright with the Tm below.
    var inv = Matrix.invert(ctm);
    ops += inv.map(function (v) { return v.toFixed(6); }).join(" ") + " cm\n";
  } else {
    var h = bounds[3] - bounds[1];
    ops += "1 0 0 -1 0 " + h.toFixed(3) + " cm\n";
  }
  for (var j = 0; j < entry.items.length; j++) {
    var item = entry.items[j];
    if (!item.text) { done++; continue; }
    var f = fontFor(item.font);
    fontDict.put(f.key, f.ref);
    var natural = textWidth(f.font, item.text, item.size);
    // Fit the fake to the original's width: stretch or squeeze within reason.
    var scale = natural > 0 && item.width > 0 ? Math.max(75, Math.min(140, 100 * item.width / natural)) : 100;
    var c = item.color || [0, 0, 0];
    ops += "BT " + c[0].toFixed(3) + " " + c[1].toFixed(3) + " " + c[2].toFixed(3) + " rg /" + f.key + " " +
      item.size.toFixed(2) + " Tf " + scale.toFixed(1) + " Tz 1 0 0 -1 " + item.x.toFixed(2) + " " +
      item.y.toFixed(2) + " Tm " + pdfString(item.text) + " Tj ET\n";
    done++;
  }
  ops += "Q\n";
  var stream = doc.addStream(ops, {});
  var contents = pageObj.get("Contents");
  var arr = doc.newArray();
  if (contents.isArray()) { for (var m = 0; m < contents.length; m++) arr.push(contents.get(m)); }
  else if (!contents.isNull()) arr.push(contents);
  arr.push(stream);
  pageObj.put("Contents", arr);
}
// garbage=4 drops the objects the redaction orphaned, so no removed text survives in the file.
doc.save(outPath, "garbage=4,compress,sanitize");
print(JSON.stringify({ replaced: done }));
