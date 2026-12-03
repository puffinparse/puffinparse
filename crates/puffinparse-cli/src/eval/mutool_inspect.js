// What a PDF holds that its text layer alone does not tell: run by `puffinparse eval anonymize
// --mode replace` as: mutool run mutool_inspect.js in.pdf
//
// Prints {"ocg": bool, "odd_images": 0, "pages": [{"rotate": 0, "invisible": 0, "image": 0.0}]}: the page's
// /Rotate (inherited), how many characters are drawn invisibly (render mode 3, as an OCR layer
// over a scan is), and the largest share of the page one image covers.
var doc = Document.openDocument(scriptArgs[0]);
var pdf = doc.isPDF() ? doc.asPDF() : null;
var noop = function () {};
var pages = [];

function rotation(obj) {
  while (obj && !obj.isNull()) {
    var r = obj.get("Rotate");
    if (r && !r.isNull()) return ((r.valueOf() % 360) + 360) % 360;
    obj = obj.get("Parent");
  }
  return 0;
}

for (var i = 0; i < doc.countPages(); i++) {
  var page = doc.loadPage(i);
  var b = page.getBounds();
  var area = Math.max(1, (b[2] - b[0]) * (b[3] - b[1]));
  var info = { rotate: pdf ? rotation(page.getObject()) : 0, invisible: 0, image: 0 };
  var image = function (img, ctm) {
    info.image = Math.max(info.image, Math.abs(ctm[0] * ctm[3] - ctm[1] * ctm[2]) / area);
  };
  var dev = {
    fillPath: noop, strokePath: noop, clipPath: noop, clipStrokePath: noop, fillText: noop, strokeText: noop,
    clipText: noop, clipStrokeText: noop, fillShade: noop, clipImageMask: noop, popClip: noop, beginMask: noop,
    endMask: noop, beginGroup: noop, endGroup: noop, beginTile: function () { return 0; }, endTile: noop,
    beginLayer: noop, endLayer: noop, close: noop, renderFlags: noop, setDefaultColorSpaces: noop,
    beginStructure: noop, endStructure: noop, beginMetatext: noop, endMetatext: noop,
    ignoreText: function (text) { text.walk({ showGlyph: function () { info.invisible++; } }); },
    fillImage: image,
    fillImageMask: image,
  };
  page.run(dev, Matrix.identity);
  pages.push(info);
}
var ocg = false;
// Images whose metadata the text route cannot remove: JPEG 2000, and JPEGs behind another filter.
var odd_images = 0;
if (pdf) {
  var o = pdf.getTrailer().get("Root").get("OCProperties");
  ocg = !!(o && !o.isNull());
  for (var k = 1; k < pdf.countObjects(); k++) {
    var so = pdf.newIndirect(k, 0);
    if (!so.isStream()) continue;
    var f = so.get("Filter");
    if (!f || f.isNull()) continue;
    var names = [];
    if (f.isArray()) { for (var q = 0; q < f.length; q++) names.push(f.get(q).toString()); }
    else names.push(f.toString());
    if (names.indexOf("/JPXDecode") >= 0 || (names.indexOf("/DCTDecode") >= 0 && names.length > 1)) odd_images++;
    // A JPEG stream that does not start like one: the edit could not clean it.
    else if (names.length == 1 && names[0] == "/DCTDecode") {
      var raw = so.readRawStream();
      if (raw.getLength() < 4 || raw.readByte(0) != 0xff || raw.readByte(1) != 0xd8) odd_images++;
    }
  }
}
print(JSON.stringify({ ocg: ocg, pages: pages, odd_images: odd_images }));
