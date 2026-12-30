/* Compact Code 128B and QR (byte, ECC M) drawing for layouts and templates. */
(function (root) {
  'use strict';

  const CODE128 = [
    '11011001100','11001101100','11001100110','10010011000','10010001100','10001001100',
    '10011001000','10011000100','10001100100','11001001000','11001000100','11000100100',
    '10110011100','10011011100','10011001110','10111001100','10011101100','10011100110',
    '11001110010','11001011100','11001001110','11011100100','11001110100','11101101110',
    '11101001100','11100101100','11100100110','11101100100','11100110100','11100110010',
    '11011011000','11011000110','11000110110','10100011000','10001011000','10001000110',
    '10110001000','10001101000','10001100010','11010001000','11000101000','11000100010',
    '10110111000','10110001110','10001101110','10111011000','10111000110','10001110110',
    '11101110110','11010001110','11000101110','11011101000','11011100010','11011101110',
    '11101011000','11101000110','11100010110','11101101000','11101100010','11100011010',
    '11101111010','11001000010','11110001010','10100110000','10100001100','10010110000',
    '10010000110','10000101100','10000100110','10110010000','10110000100','10011010000',
    '10011000010','10000110100','10000110010','11000010010','11001010000','11110111010',
    '11000010100','10001111010','10100111100','10010111100','10010011110','10111100100',
    '10011110100','10011110010','11110100100','11110010100','11110010010','11011011110',
    '11011110110','11110110110','10101111000','10100011110','10001011110','10111101000',
    '10111100010','11110101000','11110100010','10111011110','10111101110','11101011110',
    '11110101110','11010000100','11010010000','11010011100','11000111010'
  ];

  function barcodeModules(text) {
    const data = String(text || '0');
    const values = [104];
    let checksum = 104;
    for (let i = 0; i < data.length; i++) {
      const code = data.charCodeAt(i);
      const value = (code >= 32 && code <= 126) ? code - 32 : 0;
      values.push(value);
      checksum += value * (i + 1);
    }
    values.push(checksum % 103);
    values.push(106);
    return values.map((v) => CODE128[v] || CODE128[0]).join('') + '11';
  }

  function barcodeSvg(text, color) {
    const bits = barcodeModules(text);
    const quiet = 10;
    const w = bits.length + quiet * 2;
    let x = quiet;
    let rects = '';
    for (let i = 0; i < bits.length; i++) {
      if (bits[i] === '1') rects += '<rect x="' + x + '" y="0" width="1" height="40"/>';
      x += 1;
    }
    return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ' + w + ' 40" preserveAspectRatio="none" width="100%" height="100%" fill="' + (color || '#000') + '">' + rects + '</svg>';
  }

  // Minimal QR: versions 1-4, ECC M, byte mode. Enough for record ids and short field values.
  const EXP = new Array(512);
  const LOG = new Array(256);
  (function initGf() {
    let x = 1;
    for (let i = 0; i < 255; i++) {
      EXP[i] = x;
      LOG[x] = i;
      x <<= 1;
      if (x & 0x100) x ^= 0x11d;
    }
    for (let i = 255; i < 512; i++) EXP[i] = EXP[i - 255];
  })();
  function gfMul(a, b) { return (!a || !b) ? 0 : EXP[LOG[a] + LOG[b]]; }

  function rsGenerator(ecLen) {
    let poly = [1];
    for (let i = 0; i < ecLen; i++) {
      const next = new Array(poly.length + 1).fill(0);
      for (let j = 0; j < poly.length; j++) {
        next[j] ^= poly[j];
        next[j + 1] ^= gfMul(poly[j], EXP[i]);
      }
      poly = next;
    }
    return poly;
  }

  function rsEncode(data, ecLen) {
    const gen = rsGenerator(ecLen);
    const res = data.concat(new Array(ecLen).fill(0));
    for (let i = 0; i < data.length; i++) {
      const factor = res[i];
      if (!factor) continue;
      for (let j = 0; j < gen.length; j++) res[i + j] ^= gfMul(gen[j], factor);
    }
    return res.slice(data.length);
  }

  const VERSIONS = [
    null,
    { size: 21, data: 16, ec: 10, align: [] },
    { size: 25, data: 28, ec: 16, align: [18] },
    { size: 29, data: 44, ec: 26, align: [22] },
    { size: 33, data: 64, ec: 18, align: [26] },
  ];

  function pickVersion(len) {
    for (let v = 1; v <= 4; v++) {
      if (len + 2 <= VERSIONS[v].data) return v;
    }
    return 4;
  }

  function qrMatrix(text) {
    const bytes = [];
    const raw = String(text || 'SCREENTRA');
    for (let i = 0; i < raw.length; i++) bytes.push(raw.charCodeAt(i) & 0xff);
    const version = pickVersion(bytes.length);
    const spec = VERSIONS[version];
    const bits = [];
    function put(val, n) { for (let i = n - 1; i >= 0; i--) bits.push((val >> i) & 1); }
    put(0x4, 4);
    put(bytes.length, 8);
    bytes.forEach((b) => put(b, 8));
    const capacity = spec.data * 8;
    put(0, Math.min(4, capacity - bits.length));
    while (bits.length % 8) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) {
      let v = 0;
      for (let j = 0; j < 8; j++) v = (v << 1) | (bits[i + j] || 0);
      data.push(v);
    }
    const pad = [0xec, 0x11];
    let p = 0;
    while (data.length < spec.data) data.push(pad[p++ % 2]);
    const ec = rsEncode(data, spec.ec);
    const codewords = data.concat(ec);
    const size = spec.size;
    const modules = Array.from({ length: size }, () => Array(size).fill(null));
    function finder(r, c) {
      for (let y = -1; y <= 7; y++) for (let x = -1; x <= 7; x++) {
        const rr = r + y, cc = c + x;
        if (rr < 0 || cc < 0 || rr >= size || cc >= size) continue;
        const on = (x >= 0 && x <= 6 && (y === 0 || y === 6)) || (y >= 0 && y <= 6 && (x === 0 || x === 6)) || (x >= 2 && x <= 4 && y >= 2 && y <= 4);
        modules[rr][cc] = on ? 1 : 0;
      }
    }
    finder(0, 0); finder(0, size - 7); finder(size - 7, 0);
    for (let i = 8; i < size - 8; i++) {
      modules[6][i] = i % 2 === 0 ? 1 : 0;
      modules[i][6] = i % 2 === 0 ? 1 : 0;
    }
    spec.align.forEach((a) => {
      for (let y = -2; y <= 2; y++) for (let x = -2; x <= 2; x++) {
        modules[a + y][a + x] = (Math.max(Math.abs(x), Math.abs(y)) !== 1) ? 1 : 0;
      }
    });
    modules[size - 8][8] = 1;
    const reserved = modules.map((row) => row.map((v) => v !== null));
    const stream = [];
    codewords.forEach((cw) => { for (let i = 7; i >= 0; i--) stream.push((cw >> i) & 1); });
    let bit = 0;
    let dir = -1;
    let col = size - 1;
    while (col > 0) {
      if (col === 6) col--;
      for (let i = 0; i < size; i++) {
        const row = dir < 0 ? size - 1 - i : i;
        for (let dx = 0; dx < 2; dx++) {
          const c = col - dx;
          if (reserved[row][c]) continue;
          let v = stream[bit++] || 0;
          if ((row + c) % 2 === 0) v ^= 1;
          modules[row][c] = v;
        }
      }
      dir = -dir;
      col -= 2;
    }
    for (let r = 0; r < size; r++) for (let c = 0; c < size; c++) if (modules[r][c] == null) modules[r][c] = 0;
    return modules;
  }

  function qrSvg(text, color) {
    const matrix = qrMatrix(text);
    const n = matrix.length;
    let rects = '';
    for (let r = 0; r < n; r++) for (let c = 0; c < n; c++) {
      if (matrix[r][c]) rects += '<rect x="' + c + '" y="' + r + '" width="1" height="1"/>';
    }
    return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ' + n + ' ' + n + '" width="100%" height="100%" fill="' + (color || '#000') + '" shape-rendering="crispEdges">' + rects + '</svg>';
  }

  const api = { barcodeModules, barcodeSvg, qrMatrix, qrSvg };
  root.ScreentraCodeDraw = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof window !== 'undefined' ? window : globalThis);
