// 小工具: 建元素、格式化、取数据、本地存储。所有东西挂在 window.PB 下面。
(function () {
  'use strict';
  var PB = window.PB = window.PB || {};

  // h('div.cls', {attrs}, children...)
  function h(tag, attrs) {
    var parts = String(tag).split('.');
    var el = document.createElement(parts[0] || 'div');
    if (parts.length > 1) el.className = parts.slice(1).join(' ');
    var kids = Array.prototype.slice.call(arguments, 2);
    if (attrs && (typeof attrs !== 'object' || attrs.nodeType || Array.isArray(attrs))) { kids.unshift(attrs); attrs = null; }
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v == null || v === false) return;
        if (k === 'class') el.className += (el.className ? ' ' : '') + v;
        else if (k === 'style' && typeof v === 'object') Object.assign(el.style, v);
        else if (k.slice(0, 2) === 'on' && typeof v === 'function') el.addEventListener(k.slice(2), v);
        else if (k === 'html') el.innerHTML = v;
        else if (v === true) el.setAttribute(k, '');
        else el.setAttribute(k, v);
      });
    }
    (function add(list) {
      list.forEach(function (c) {
        if (c == null || c === false) return;
        if (Array.isArray(c)) add(c);
        else el.appendChild(c.nodeType ? c : document.createTextNode(String(c)));
      });
    })(kids);
    return el;
  }
  PB.h = h;

  function group(n, digits) {
    var s = Math.abs(n).toFixed(digits);
    var p = s.split('.');
    p[0] = p[0].replace(/\B(?=(\d{3})+(?!\d))/g, ',');
    return p.join('.');
  }

  var fmt = PB.fmt = {
    // 金额: 1,234.56
    money: function (x, digits) {
      if (x == null || isNaN(x)) return '–';
      digits = digits == null ? 2 : digits;
      var s = group(x, digits);
      return (x < 0 && Math.abs(x) >= Math.pow(10, -digits) / 2 ? '-' : '') + s;
    },
    // 带正负号
    signed: function (x, digits) {
      if (x == null || isNaN(x)) return '–';
      var s = fmt.money(x, digits);
      return x > 0 && s !== '0.00' ? '+' + s : s;
    },
    // 大数字缩写: 1.2 万
    compact: function (x) {
      if (x == null || isNaN(x)) return '–';
      var a = Math.abs(x), sign = x < 0 ? '-' : '';
      if (a >= 1e8) return sign + (a / 1e8).toFixed(2) + ' 亿';
      if (a >= 1e4) return sign + (a / 1e4).toFixed(a >= 1e6 ? 0 : 1) + ' 万';
      return sign + group(a, a >= 100 ? 0 : 2);
    },
    pct: function (a, b) {
      if (!b) return '–';
      return Math.round(a * 100 / b) + '%';
    },
    shares: function (x) {
      if (x == null || isNaN(x)) return '–';
      return group(x, Math.abs(x) >= 100 ? 0 : 2).replace(/^/, x < 0 ? '-' : '');
    },
    price: function (p) {
      if (p == null || isNaN(p)) return '–';
      var c = p * 100;
      return (Math.abs(c - Math.round(c)) < 0.05 ? Math.round(c) : c.toFixed(1)) + '¢';
    },
    addr: function (w) {
      if (!w) return '';
      return w.slice(0, 6) + '…' + w.slice(-4);
    },
    // 时间(看板时区): "22:15"、"12-06 22:15"、"22:15:07"
    time: function (ts, withDate, withSec) {
      if (!ts) return '–';
      var d = PB.zoned(ts);
      var hm = pad(d.h) + ':' + pad(d.mi) + (withSec ? ':' + pad(d.s) : '');
      return withDate ? pad(d.mo) + '-' + pad(d.d) + ' ' + hm : hm;
    },
    dur: function (secs) {
      secs = Math.abs(Math.round(secs));
      if (secs < 10) return secs + ' 秒';
      if (secs < 90) return secs + ' 秒';
      if (secs < 5400) return Math.round(secs / 60) + ' 分';
      if (secs < 172800) return (secs / 3600).toFixed(1).replace(/\.0$/, '') + ' 小时';
      return Math.round(secs / 86400) + ' 天';
    }
  };
  function pad(n) { return (n < 10 ? '0' : '') + n; }
  PB.pad = pad;

  // 按看板的时区把时间拆开(浏览器自己的时区可能不一样)
  var dtf = null;
  PB.setZone = function (tz) {
    try {
      dtf = new Intl.DateTimeFormat('en-CA', { timeZone: tz, hourCycle: 'h23', year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' });
    } catch (e) { dtf = null; }
  };
  PB.zoned = function (ts) {
    var date = new Date(ts * 1000);
    if (!dtf) return { y: date.getFullYear(), mo: date.getMonth() + 1, d: date.getDate(), h: date.getHours(), mi: date.getMinutes(), s: date.getSeconds() };
    var o = {};
    dtf.formatToParts(date).forEach(function (p) { o[p.type] = p.value; });
    return { y: +o.year, mo: +o.month, d: +o.day, h: +o.hour % 24, mi: +o.minute, s: +o.second };
  };

  PB.dates = {
    valid: function (s) { return /^\d{4}-\d{2}-\d{2}$/.test(s || '') && !isNaN(Date.parse(s + 'T00:00:00Z')); },
    add: function (s, n) {
      var d = new Date(Date.parse(s + 'T00:00:00Z') + n * 86400000);
      return d.toISOString().slice(0, 10);
    },
    label: function (s) {
      if (!s) return '';
      var wd = '日一二三四五六'[new Date(Date.parse(s + 'T00:00:00Z')).getUTCDay()];
      return s.slice(5) + ' 周' + wd;
    }
  };

  // 钱包类型(链上查的, 见 chain.rs): 接口给带 wallet 的对象加了 wk, 记下来, 哪个页面画地址都能用
  PB.wk = {};
  function collectKinds(v, depth) {
    if (!v || typeof v !== 'object' || depth > 6) return;
    if (Array.isArray(v)) { for (var i = 0; i < v.length; i++) collectKinds(v[i], depth + 1); return; }
    if (v.wk && typeof v.wallet === 'string') PB.wk[v.wallet] = v.wk;
    for (var k in v) if (v[k] && typeof v[k] === 'object') collectKinds(v[k], depth + 1);
  }

  // 取数据
  PB.api = function (path, opts) {
    opts = opts || {};
    var init = { method: opts.method || 'GET', headers: {}, credentials: 'same-origin' };
    if (opts.body !== undefined) { init.body = JSON.stringify(opts.body); init.headers['Content-Type'] = 'application/json'; }
    return fetch(path, init).then(function (r) {
      if (r.status === 401) { window.location.href = '/login'; throw new Error('需要登录'); }
      return r.json().catch(function () { return { error: '接口返回的不是 JSON (HTTP ' + r.status + ')' }; }).then(function (j) {
        if (!r.ok || (j && j.error)) throw new Error((j && j.error) || ('HTTP ' + r.status));
        collectKinds(j, 0);
        return j;
      });
    });
  };
  PB.qs = function (obj) {
    return Object.keys(obj).filter(function (k) { return obj[k] !== '' && obj[k] != null; }).map(function (k) {
      return encodeURIComponent(k) + '=' + encodeURIComponent(obj[k]);
    }).join('&');
  };

  PB.store = {
    get: function (k, d) { try { var v = localStorage.getItem('poly.' + k); return v == null ? d : JSON.parse(v); } catch (e) { return d; } },
    set: function (k, v) { try { localStorage.setItem('poly.' + k, JSON.stringify(v)); } catch (e) { /* 隐私模式 */ } }
  };

  // 盈亏的颜色类
  PB.tone = function (x) { return x > 0 ? 'gain' : x < 0 ? 'loss' : 'flat'; };

  PB.copy = function (text) {
    if (navigator.clipboard) return navigator.clipboard.writeText(text);
    var t = h('textarea', { style: { position: 'fixed', opacity: 0 } }, text);
    document.body.appendChild(t); t.select();
    try { document.execCommand('copy'); } catch (e) { /* ignore */ }
    document.body.removeChild(t);
    return Promise.resolve();
  };

  PB.toast = function (msg, bad) {
    var box = document.getElementById('toast');
    if (!box) return;
    var el = h('div.toast' + (bad ? '.bad' : ''), msg);
    box.appendChild(el);
    setTimeout(function () { el.classList.add('out'); }, 2600);
    setTimeout(function () { if (el.parentNode) el.parentNode.removeChild(el); }, 3200);
  };
})();
