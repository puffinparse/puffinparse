// Replace values in a PDF's text layer: remove the original characters, write fakes in their place.
// Run by `puffinparse eval anonymize --mode replace` as: mutool run mutool_replace.js in.pdf out.pdf plan.json
//
// plan.json: {"pages": [{"page": 0, "items": [{"rect": [x0, y0, x1, y1], "x": 10, "y": 28,
//   "size": 10, "font": "Times-Roman", "color": [0, 0, 0], "width": 42, "text": "Laura", "kind": "person"}]}]}
// Coordinates are PDF points with a top-left origin (as mutool's stext reports them); `x`/`y` is
// the first original character's baseline origin, `width` the original's width.
//
// Every page, whether or not it has values to replace, also loses whatever text lies outside its
// visible area (crop box) and its annotations; the document loses its metadata (Info, XMP),
// outlines, names (attachments, JavaScript), forms, structure tree and other extras, so nothing
// but the page content itself is carried into the copy.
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
    else if (s.charCodeAt(i) > 126 || s.charCodeAt(i) < 32) out += "?";
    else out += c;
  }
  return out + ")";
}

function textWidth(f, text, size) {
  var w = 0;
  for (var i = 0; i < text.length; i++) w += f.advanceGlyph(f.encodeCharacter(text.charCodeAt(i)), 0);
  return w * size;
}

function rotation(obj) {
  while (obj && !obj.isNull()) {
    var r = obj.get("Rotate");
    if (r && !r.isNull()) return ((r.valueOf() % 360) + 360) % 360;
    obj = obj.get("Parent");
  }
  return 0;
}

function drop(obj, keys) {
  if (!obj || obj.isNull()) return;
  for (var k = 0; k < keys.length; k++) {
    var v = obj.get(keys[k]);
    if (v && !v.isNull()) obj.delete(keys[k]);
  }
}

var byPage = {};
for (var e = 0; e < plan.pages.length; e++) byPage[plan.pages[e].page] = plan.pages[e].items;

for (var p = 0; p < doc.countPages(); p++) {
  var items = byPage[p] || [];
  var page = doc.loadPage(p);
  var pageObj = page.getObject();
  // The fakes are written left to right: never on a turned page (those go through the scan route).
  if (items.length && rotation(pageObj) !== 0) throw new Error("page " + (p + 1) + " is rotated");
  // Text outside the visible area is removed too: four boxes around the crop box.
  var b = page.getBounds(), M = 100000;
  var outside = [[-M, -M, M, b[1]], [-M, b[3], M, M], [-M, b[1], b[0], b[3]], [b[2], b[1], M, b[3]]];
  // Off the page, text and the pixels of images go (an image drawn there is never seen, but a
  // parser could still read it).
  for (var o = 0; o < outside.length; o++) page.createAnnotation("Redact").setRect(outside[o]);
  page.applyRedactions(false, 2, 0, 0);
  // Under the values, only the text goes: no black boxes, images and line art untouched.
  for (var i = 0; i < items.length; i++) page.createAnnotation("Redact").setRect(items[i].rect);
  if (items.length) page.applyRedactions(false, 0, 0, 0);
  pageObj = page.getObject();
  drop(pageObj, ["Annots", "Metadata", "Thumb", "PieceInfo", "AA", "B"]);
  if (!items.length) continue;
  // The page's transform maps PDF space (bottom-left origin, any MediaBox offset) to the
  // top-left device space stext reports; its inverse takes our coordinates back.
  var ctm = page.getTransform ? page.getTransform() : null;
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
    ops += "1 0 0 -1 0 " + (b[3] - b[1]).toFixed(3) + " cm\n";
  }
  for (var j = 0; j < items.length; j++) {
    var item = items[j];
    if (!item.text) { done++; continue; }
    var f = fontFor(item.font);
    fontDict.put(f.key, f.ref);
    var natural = textWidth(f.font, item.text, item.size);
    // Fit the fake to the original's width: stretch or squeeze within reason (an email address
    // may be squeezed further, its fake can be longer than the original).
    var min = item.kind === "email" ? 60 : 75;
    var scale = natural > 0 && item.width > 0 ? Math.max(min, Math.min(140, 100 * item.width / natural)) : 100;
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

// JPEG images are kept byte for byte, and so would be everything a JPEG can carry besides its
// pixels: EXIF, XMP, ICC profiles, IPTC / Photoshop data, comments, a JFIF thumbnail, bytes after
// its end. Only what decoding needs is kept: SOI, APP0 (JFIF, without a thumbnail), APP14 (Adobe),
// the tables (DQT, DHT, DAC, DRI), the frame header, the scans with their data, DNL, and EOI;
// nothing after EOI. (JPEG 2000 images and JPEGs behind another filter, and inline JPEGs with
// metadata, go through the scan route instead.)
function isKept(m) {
  return m == 0xdb || m == 0xc4 || m == 0xcc || m == 0xdd || m == 0xdc || m == 0xda ||
    (m >= 0xc0 && m <= 0xcf && m != 0xc4 && m != 0xc8 && m != 0xcc);
}
function stripJpeg(b) {
  var n = b.getLength();
  if (n < 4 || b.readByte(0) != 0xff || b.readByte(1) != 0xd8) return null;
  var out = new Buffer();
  out.writeByte(0xff);
  out.writeByte(0xd8);
  var i = 2;
  while (i < n) {
    if (b.readByte(i) != 0xff) {
      // Entropy-coded data after a scan header: copy it up to the next marker.
      var j = i;
      while (j < n) {
        if (b.readByte(j) == 0xff && j + 1 < n) {
          var nx = b.readByte(j + 1);
          if (nx != 0 && !(nx >= 0xd0 && nx <= 0xd7)) break;
        }
        j++;
      }
      out.writeBuffer(b.slice(i, j));
      i = j;
      continue;
    }
    if (i + 1 >= n) break;
    var m = b.readByte(i + 1);
    if (m == 0xff) { i++; continue; }
    if (m == 0xd9) { out.writeByte(0xff); out.writeByte(0xd9); break; }
    if (m == 0x00 || m == 0x01 || (m >= 0xd0 && m <= 0xd7)) { out.writeByte(0xff); out.writeByte(m); i += 2; continue; }
    if (i + 4 > n) break;
    var len = (b.readByte(i + 2) << 8) | b.readByte(i + 3);
    var end = Math.min(n, i + 2 + len);
    var isJfif = m == 0xe0 && len >= 16 && b.readByte(i + 4) == 0x4a && b.readByte(i + 5) == 0x46 &&
      b.readByte(i + 6) == 0x49 && b.readByte(i + 7) == 0x46 && b.readByte(i + 8) == 0;
    var isAdobe = m == 0xee && len >= 14 && b.readByte(i + 4) == 0x41 && b.readByte(i + 5) == 0x64 &&
      b.readByte(i + 6) == 0x6f && b.readByte(i + 7) == 0x62 && b.readByte(i + 8) == 0x65;
    if (isJfif) {
      // The canonical JFIF header: version, units and density from the original, no thumbnail.
      out.writeByte(0xff); out.writeByte(0xe0); out.writeByte(0); out.writeByte(16);
      var jfif = [0x4a, 0x46, 0x49, 0x46, 0];
      for (var q = 0; q < 5; q++) out.writeByte(jfif[q]);
      for (q = 9; q < 16; q++) out.writeByte(b.readByte(i + q));
      out.writeByte(0); out.writeByte(0);
    } else if (isAdobe) {
      // The standard Adobe header: only the colour transform byte comes from the original.
      out.writeByte(0xff); out.writeByte(0xee); out.writeByte(0); out.writeByte(14);
      var adobe = [0x41, 0x64, 0x6f, 0x62, 0x65, 0, 100, 0, 0, 0, 0];
      for (q = 0; q < 11; q++) out.writeByte(adobe[q]);
      out.writeByte(b.readByte(i + 15));
    } else if (isKept(m)) {
      out.writeBuffer(b.slice(i, end));
    }
    i = end;
  }
  return out;
}
function onlyFilter(obj, name) {
  var f = obj.get("Filter");
  if (!f || f.isNull()) return false;
  if (f.isArray()) return f.length == 1 && f.get(0).toString() == name;
  return f.toString() == name;
}
// Dictionaries rebuilt from the keys a viewer needs: any other key (a private "/Owner" whose
// value is a name or string holding personal data) goes.
var PAGE_KEYS = ["Type", "Parent", "Resources", "MediaBox", "CropBox", "BleedBox", "TrimBox", "ArtBox", "Contents",
  "Rotate", "Group", "UserUnit", "Tabs"];
var PAGES_KEYS = ["Type", "Parent", "Kids", "Count", "Resources", "MediaBox", "CropBox", "Rotate"];
var IMAGE_KEYS = ["Type", "Subtype", "Width", "Height", "ColorSpace", "BitsPerComponent", "Filter", "DecodeParms",
  "Decode", "Interpolate", "ImageMask", "Mask", "SMask", "Length", "Intent", "Matte", "SMaskInData"];
function keepOnly(obj, keys) {
  var gone = [];
  obj.forEach(function (v, key) { if (keys.indexOf(String(key)) < 0) gone.push(key); });
  for (var g = 0; g < gone.length; g++) obj.delete(gone[g]);
}
function val(obj, key) {
  var v = obj.get(key);
  return v && !v.isNull() ? v.valueOf() : null;
}
function components(img) {
  if (val(img, "ImageMask") === true) return 1;
  var cs = img.get("ColorSpace");
  if (cs.isArray()) cs = cs.get(0).toString() == "/ICCBased" ? cs.get(1).get("N").valueOf() : cs.get(0).toString();
  if (typeof cs === "number") return cs;
  cs = String(cs);
  if (cs == "/DeviceGray" || cs == "/CalGray" || cs == "/Indexed" || cs == "/G") return 1;
  if (cs == "/DeviceRGB" || cs == "/CalRGB" || cs == "/Lab" || cs == "/RGB") return 3;
  if (cs == "/DeviceCMYK" || cs == "/CMYK") return 4;
  return 0;
}
function filters(obj) {
  var f = obj.get("Filter");
  var out = [];
  if (!f || f.isNull()) return out;
  if (f.isArray()) { for (var q = 0; q < f.length; q++) out.push(f.get(q).toString()); }
  else out.push(f.toString());
  return out;
}
for (var k = 1; k < doc.countObjects(); k++) {
  var so = doc.newIndirect(k, 0);
  if (!so.isDictionary()) continue;
  var type = String(so.get("Type")), subtype = String(so.get("Subtype"));
  if (type == "/Page") { keepOnly(so, PAGE_KEYS); continue; }
  if (type == "/Pages") { keepOnly(so, PAGES_KEYS); continue; }
  if (!so.isStream() || subtype != "/Image") continue;
  keepOnly(so, IMAGE_KEYS);
  var fs = filters(so);
  if (fs.length == 1 && fs[0] == "/DCTDecode") {
    var clean = stripJpeg(so.readRawStream());
    // The route check sends such a document through OCR; never keep a JPEG left uncleaned.
    if (!clean) throw new Error("a JPEG image that cannot be read");
    so.writeRawStream(clean);
    continue;
  }
  // Pixels stored without a lossy or special codec: anything after the last pixel row goes.
  var special = fs.some(function (f) { return ["/DCTDecode", "/JPXDecode", "/JBIG2Decode", "/CCITTFaxDecode"].indexOf(f) >= 0; });
  var comps = components(so), bpc = val(so, "ImageMask") === true ? 1 : val(so, "BitsPerComponent");
  var w = val(so, "Width"), h = val(so, "Height");
  if (special || !comps || !bpc || !w || !h) continue;
  var need = h * Math.ceil(w * comps * bpc / 8);
  var data = so.readStream();
  if (data.getLength() > need) so.writeStream(data.slice(0, need));
}

// Nothing but the pages: no document metadata, outlines, attachments, scripts, forms, tags.
var trailer = doc.getTrailer();
drop(trailer, ["Info"]);
drop(trailer.get("Root"), ["Metadata", "Outlines", "Names", "Dests", "AcroForm", "StructTreeRoot", "MarkInfo",
  "OpenAction", "AA", "PageLabels", "Threads", "PieceInfo", "Perms", "Legal", "SpiderInfo", "Collection", "URI"]);
// XMP packets and private data also hang off images and forms: walk each page's resources.
function cleanResources(res, depth) {
  if (!res || res.isNull() || depth > 4) return;
  var xo = res.get("XObject");
  if (!xo || xo.isNull() || !xo.isDictionary()) return;
  xo.forEach(function (v) {
    if (!v || v.isNull() || !v.isDictionary()) return;
    drop(v, ["Metadata", "PieceInfo"]);
    cleanResources(v.get("Resources"), depth + 1);
  });
}
for (var q = 0; q < doc.countPages(); q++) cleanResources(doc.findPage(q).get("Resources"), 0);
// garbage=4 drops the objects the redaction orphaned, so no removed text survives in the file.
// encrypt=no: a PDF that opened with an empty password is written without its encryption.
doc.save(outPath, "garbage=4,compress,sanitize,encrypt=no");
print(JSON.stringify({ replaced: done }));
