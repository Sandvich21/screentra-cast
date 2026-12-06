/* E-sign calculated fields: the browser twin of src/esign/expr.rs.
 * Same closed grammar (numbers, 'strings', field refs like qty or items.line_total,
 * + - * / %, comparisons, AND/OR/NOT, and the functions below). No eval, no
 * Function(), no property access: a template expression can only read form
 * values. The server recomputes every value on submit and refuses a mismatch. */
(function (root) {
  'use strict';
  const MAX_EXPR_LEN = 512, MAX_DEPTH = 32;
  const FUNCTIONS = ['SUM', 'MIN', 'MAX', 'AVG', 'COUNT', 'ROUND', 'FLOOR', 'CEIL', 'ABS', 'IF', 'HOURS', 'MINUTES', 'DAYS', 'COALESCE'];
  const ARITY = { SUM: [1, 99], MIN: [1, 99], MAX: [1, 99], AVG: [1, 99], COUNT: [1, 99], COALESCE: [1, 99], ROUND: [1, 2], FLOOR: [1, 1], CEIL: [1, 1], ABS: [1, 1], IF: [3, 3], HOURS: [2, 2], MINUTES: [2, 2], DAYS: [2, 2] };

  function lex(src) {
    if (src.length > MAX_EXPR_LEN) throw new Error('Expression is longer than ' + MAX_EXPR_LEN + ' characters');
    const out = []; let i = 0;
    while (i < src.length) {
      const c = src[i];
      if (/\s/.test(c)) { i++; continue; }
      if (/[0-9]/.test(c) || (c === '.' && /[0-9]/.test(src[i + 1] || ''))) {
        const s = i; while (i < src.length && /[0-9.]/.test(src[i])) i++;
        const t = src.slice(s, i); const n = Number(t);
        if (!isFinite(n) || (t.match(/\./g) || []).length > 1) throw new Error("Bad number '" + t + "'");
        out.push({ t: 'num', v: n }); continue;
      }
      if (c === "'" || c === '"') {
        const q = c; i++; let s = '';
        while (i < src.length && src[i] !== q) { if (src.charCodeAt(i) < 32) throw new Error('Control character in string'); s += src[i++]; }
        if (i >= src.length) throw new Error('Unterminated string');
        i++; out.push({ t: 'str', v: s }); continue;
      }
      if (/[A-Za-z_]/.test(c)) {
        const s = i; while (i < src.length && /[A-Za-z0-9_.]/.test(src[i])) i++;
        const t = src.slice(s, i);
        if (t.endsWith('.') || t.includes('..') || (t.match(/\./g) || []).length > 1) throw new Error("Bad name '" + t + "'");
        out.push({ t: 'id', v: t }); continue;
      }
      const two = src.slice(i, i + 2);
      if (['<=', '>=', '==', '!=', '&&', '||', '<>'].includes(two)) { out.push({ t: 'op', v: two === '<>' ? '!=' : two }); i += 2; continue; }
      if ('()'.includes(c)) { out.push({ t: c }); i++; continue; }
      if (c === ',') { out.push({ t: ',' }); i++; continue; }
      if ('+-*/%<>!'.includes(c)) { out.push({ t: 'op', v: c }); i++; continue; }
      if (c === '=') { out.push({ t: 'op', v: '==' }); i++; continue; }
      throw new Error("Unexpected character '" + c + "'");
    }
    return out;
  }

  function parse(src) {
    const toks = lex(String(src));
    if (!toks.length) throw new Error('Expression is empty');
    let pos = 0, depth = 0;
    const peek = () => toks[pos];
    const isOp = (v) => peek() && peek().t === 'op' && peek().v === v;
    const isWord = (w) => peek() && peek().t === 'id' && peek().v.toUpperCase() === w;
    function or() { let l = and(); while (isOp('||') || isWord('OR')) { pos++; l = { k: 'bin', op: 'or', a: l, b: and() }; } return l; }
    function and() { let l = cmp(); while (isOp('&&') || isWord('AND')) { pos++; l = { k: 'bin', op: 'and', a: l, b: cmp() }; } return l; }
    function cmp() {
      const l = add();
      const p = peek();
      if (p && p.t === 'op' && ['<', '<=', '>', '>=', '==', '!='].includes(p.v)) { pos++; return { k: 'bin', op: p.v, a: l, b: add() }; }
      return l;
    }
    function add() { let l = mul(); while (isOp('+') || isOp('-')) { const op = toks[pos++].v; l = { k: 'bin', op, a: l, b: mul() }; } return l; }
    function mul() { let l = unary(); while (isOp('*') || isOp('/') || isOp('%')) { const op = toks[pos++].v; l = { k: 'bin', op, a: l, b: unary() }; } return l; }
    function unary() {
      if (++depth > MAX_DEPTH) throw new Error('Expression is nested too deeply');
      let out;
      if (isOp('-')) { pos++; out = { k: 'neg', a: unary() }; }
      else if (isOp('+')) { pos++; out = unary(); }
      else if (isOp('!') || isWord('NOT')) { pos++; out = { k: 'not', a: unary() }; }
      else out = primary();
      depth--; return out;
    }
    function primary() {
      const t = toks[pos++];
      if (!t) throw new Error('Expression ended early');
      if (t.t === 'num') return { k: 'lit', v: t.v };
      if (t.t === 'str') return { k: 'lit', v: t.v };
      if (t.t === '(') { const e = or(); if (!toks[pos] || toks[pos].t !== ')') throw new Error("Missing ')'"); pos++; return e; }
      if (t.t === 'id') {
        const up = t.v.toUpperCase();
        if (up === 'TRUE') return { k: 'lit', v: true };
        if (up === 'FALSE') return { k: 'lit', v: false };
        if (up === 'NULL') return { k: 'lit', v: null };
        if (peek() && peek().t === '(') {
          if (!FUNCTIONS.includes(up)) throw new Error("Unknown function '" + t.v + "'");
          pos++; const args = [];
          if (!(peek() && peek().t === ')')) {
            for (;;) { args.push(or()); if (peek() && peek().t === ',') { pos++; continue; } break; }
          }
          if (!toks[pos] || toks[pos].t !== ')') throw new Error("Missing ')' after " + up + '(');
          pos++;
          const [lo, hi] = ARITY[up];
          if (args.length < lo || args.length > hi) throw new Error('Wrong number of arguments for ' + up + '()');
          return { k: 'call', f: up, args };
        }
        if (['AND', 'OR', 'NOT'].includes(up)) throw new Error("Unexpected '" + t.v + "'");
        return { k: 'ref', n: t.v };
      }
      throw new Error('Unexpected ' + (t.v ? "'" + t.v + "'" : "'" + t.t + "'"));
    }
    const e = or();
    if (pos < toks.length) throw new Error('Unexpected token at the end');
    return e;
  }

  function refs(e, out) {
    out = out || [];
    if (!e) return out;
    if (e.k === 'ref') { if (!out.includes(e.n)) out.push(e.n); }
    else if (e.k === 'neg' || e.k === 'not') refs(e.a, out);
    else if (e.k === 'bin') { refs(e.a, out); refs(e.b, out); }
    else if (e.k === 'call') e.args.forEach((a) => refs(a, out));
    return out;
  }

  const cleanFloat = (n) => { if (n === 0) return 0; const r = Math.round(n * 1e9) / 1e9; return r === 0 ? 0 : r; };
  function roundTo(x, places) {
    const p = Math.max(0, Math.min(6, Math.trunc(places || 0)));
    const f = Math.pow(10, p);
    const r = Math.floor(Math.abs(x) * f + 0.5 + 1e-9) / f;
    return cleanFloat(x < 0 ? -r : r);
  }
  const isBlank = (v) => v === null || v === undefined || (typeof v === 'string' && v.trim() === '');
  function num(v) {
    if (v === null || v === undefined) return 0;
    if (typeof v === 'number') return v;
    if (typeof v === 'boolean') return v ? 1 : 0;
    if (typeof v === 'string') { if (!v.trim()) return 0; const n = Number(v.trim()); if (!isFinite(n)) throw new Error("'" + v + "' is not a number"); return n; }
    if (Array.isArray(v)) throw new Error('A list cannot be used as a number; use SUM()');
    return 0;
  }
  const truthy = (v) => v === null || v === undefined ? false : typeof v === 'number' ? v !== 0 : typeof v === 'string' ? v !== '' : Array.isArray(v) ? v.length > 0 : !!v;
  function timeMinutes(s) {
    if (typeof s !== 'string') return null;
    const parts = s.trim().split(':');
    if (parts.length < 2 || parts.length > 3 || parts.some((p) => !/^[0-9]{1,2}$/.test(p))) return null;
    const h = +parts[0], m = +parts[1], sec = parts[2] === undefined ? 0 : +parts[2];
    if (h > 23 || m > 59 || sec > 59) return null;
    return h * 60 + m;
  }
  function dateDays(s) {
    if (typeof s !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(s.trim())) return null;
    const [y, mo, d] = s.trim().split('-').map(Number);
    const t = Date.UTC(y, mo - 1, d);
    const back = new Date(t);
    if (back.getUTCFullYear() !== y || back.getUTCMonth() !== mo - 1 || back.getUTCDate() !== d) return null;
    return Math.round(t / 86400000);
  }
  const flatten = (args) => args.reduce((acc, a) => acc.concat(Array.isArray(a) ? a : [a]), []);
  const nums = (args) => flatten(args).filter((v) => !isBlank(v)).map(num);
  function compare(a, b) {
    if (typeof a === 'string' && typeof b === 'string') return a < b ? -1 : a > b ? 1 : 0;
    if (a === null && b === null) return 0;
    let x, y; try { x = num(a); y = num(b); } catch (_) { return null; }
    return x < y ? -1 : x > y ? 1 : x === y ? 0 : null;
  }

  function evaluate(e, lookup) {
    switch (e.k) {
      case 'lit': return e.v;
      case 'ref': { const v = lookup(e.n); if (v === undefined) throw new Error("Unknown field '" + e.n + "'"); return v; }
      case 'neg': return -num(evaluate(e.a, lookup));
      case 'not': return !truthy(evaluate(e.a, lookup));
      case 'bin': {
        if (e.op === 'and') return truthy(evaluate(e.a, lookup)) && truthy(evaluate(e.b, lookup));
        if (e.op === 'or') return truthy(evaluate(e.a, lookup)) || truthy(evaluate(e.b, lookup));
        const l = evaluate(e.a, lookup), r = evaluate(e.b, lookup);
        switch (e.op) {
          case '+': return num(l) + num(r);
          case '-': return num(l) - num(r);
          case '*': return num(l) * num(r);
          case '/': { const d = num(r); return d === 0 ? null : num(l) / d; }
          case '%': { const d = num(r); return d === 0 ? null : num(l) % d; }
          case '==': return compare(l, r) === 0;
          case '!=': return compare(l, r) !== 0;
          case '<': return compare(l, r) === -1;
          case '<=': { const c = compare(l, r); return c === -1 || c === 0; }
          case '>': return compare(l, r) === 1;
          case '>=': { const c = compare(l, r); return c === 1 || c === 0; }
        }
        throw new Error('Bad operator');
      }
      case 'call': {
        if (e.f === 'IF') return truthy(evaluate(e.args[0], lookup)) ? evaluate(e.args[1], lookup) : evaluate(e.args[2], lookup);
        const v = e.args.map((a) => evaluate(a, lookup));
        switch (e.f) {
          case 'SUM': return nums(v).reduce((a, b) => a + b, 0);
          case 'MIN': { const n = nums(v); return n.length ? Math.min(...n) : null; }
          case 'MAX': { const n = nums(v); return n.length ? Math.max(...n) : null; }
          case 'AVG': { const n = nums(v); return n.length ? n.reduce((a, b) => a + b, 0) / n.length : null; }
          case 'COUNT': return flatten(v).filter((x) => !isBlank(x)).length;
          case 'COALESCE': { const f = flatten(v).find((x) => x !== null && x !== undefined && x !== ''); return f === undefined ? null : f; }
          case 'ROUND': return v[0] === null ? null : roundTo(num(v[0]), v.length > 1 ? num(v[1]) : 0);
          case 'FLOOR': return v[0] === null ? null : Math.floor(num(v[0]));
          case 'CEIL': return v[0] === null ? null : Math.ceil(num(v[0]));
          case 'ABS': return v[0] === null ? null : Math.abs(num(v[0]));
          case 'HOURS': case 'MINUTES': {
            const a = timeMinutes(v[0]), b = timeMinutes(v[1]);
            if (a === null || b === null) return null;
            const mins = b >= a ? b - a : b + 1440 - a;
            return e.f === 'HOURS' ? mins / 60 : mins;
          }
          case 'DAYS': { const a = dateDays(v[0]), b = dateDays(v[1]); return a === null || b === null ? null : b - a; }
        }
        throw new Error("Unknown function '" + e.f + "'");
      }
    }
    throw new Error('Bad expression');
  }

  const toJson = (v) => (typeof v === 'number' ? (isFinite(v) ? cleanFloat(v) : null) : v === undefined ? null : v);
  function evalStr(src, lookup) { return toJson(evaluate(parse(src), lookup)); }

  /* Run every calculation of a template definition over form values
   * ({fields, sections}) and return {fields, sections, groups} like the server. */
  function computeAll(def, values) {
    const header = {}; const inF = (values && values.fields) || {}; const inS = (values && values.sections) || {};
    const errors = [];
    const look = (scopes) => (n) => { for (const s of scopes) if (Object.prototype.hasOwnProperty.call(s, n)) return s[n]; return undefined; };
    const safe = (src, scopes, key) => { try { return evalStr(src, look(scopes)); } catch (err) { errors.push({ key, message: err.message }); return null; } };
    for (const f of def.fields || []) {
      if (f.type === 'signature') continue;
      if (f.type === 'calc') header[f.key] = safe(f.expr, [header], f.key);
      else header[f.key] = isBlank(inF[f.key]) ? (f.default !== undefined ? f.default : null) : inF[f.key];
    }
    const sections = {}, groups = {}, columns = {};
    for (const s of def.sections || []) {
      const rows = (inS[s.key] || []).filter((r) => s.columns.some((c) => c.type !== 'calc' && !isBlank(r[c.key])));
      const out = rows.map((r, i) => {
        const row = {};
        for (const c of s.columns) {
          if (c.type === 'calc') row[c.key] = safe(c.expr, [row, header], s.key + '.' + i + '.' + c.key);
          else row[c.key] = isBlank(r[c.key]) ? (c.default !== undefined ? c.default : null) : r[c.key];
        }
        return row;
      });
      for (const c of s.columns) columns[s.key + '.' + c.key] = out.map((r) => (r[c.key] === undefined ? null : r[c.key]));
      for (const g of s.group_totals || []) {
        const m = new Map();
        for (const r of out) { const k = r[g.group_by]; if (k === null || k === undefined || k === '') continue; m.set(String(k), (m.get(String(k)) || 0) + (typeof r[g.sum] === 'number' ? r[g.sum] : 0)); }
        groups[g.key] = [...m.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)).map(([group, value]) => ({ group, value: cleanFloat(value) }));
      }
      sections[s.key] = out;
    }
    for (const t of def.totals || []) header[t.key] = safe(t.expr, [header, columns], t.key);
    return { fields: header, sections, groups, errors };
  }

  function display(v, format) {
    if (v === null || v === undefined || v === '') return '';
    if (typeof v === 'boolean') return v ? 'Yes' : 'No';
    if (typeof v === 'number') {
      if (format === 'currency') { const r = roundTo(Math.abs(v), 2); return (v < 0 ? '-' : '') + '$' + r.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 }); }
      if (format === 'hours') return roundTo(v, 2).toFixed(2);
      if (format === 'integer') return String(roundTo(v, 0));
      return String(cleanFloat(v));
    }
    return String(v);
  }

  /* http(s) only, no credentials, no spaces; returns the normalised URL or throws. */
  function cleanLink(raw) {
    const s = String(raw || '').trim();
    if (s.length > 2048) throw new Error('Links can be at most 2048 characters');
    if (/[\s\u0000-\u001f\u007f]/.test(s)) throw new Error('Links cannot contain spaces');
    let u; try { u = new URL(s); } catch (_) { throw new Error('Enter a full link starting with https://'); }
    if (u.protocol !== 'http:' && u.protocol !== 'https:') throw new Error('Only http and https links are allowed');
    if (!u.hostname) throw new Error('The link needs a website address');
    if (u.username || u.password) throw new Error('Links cannot contain a user name or password');
    return u.href;
  }

  const api = { parse, refs, evaluate, evalStr, computeAll, roundTo, cleanFloat, timeMinutes, display, cleanLink, FUNCTIONS };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.EsignExpr = api;
})(typeof window !== 'undefined' ? window : globalThis);
