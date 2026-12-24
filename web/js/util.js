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
        else if (k === 'style') { if (typeof v === 'object') Object.assign(el.style, v); }
        else if (k.slice(0, 2) === 'on' && typeof v === 'function') el.addEventListener(k.slice(2), v);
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

  // 四舍五入后是不是 0("0"、"0.00"): 是 0 就不带正负号, 免得出现 +0、-0
  function nonZero(s) { return /[1-9]/.test(s); }

  var fmt = PB.fmt = {
    // 金额: 1,234.56
    money: function (x, digits) {
      if (x == null || isNaN(x)) return '–';
      digits = digits == null ? 2 : digits;
      var s = group(x, digits);
      return (x < 0 && nonZero(s) ? '-' : '') + s;
    },
    // 整数(带千分位)
    int: function (x) { return fmt.money(x, 0); },
    // 带正负号
    signed: function (x, digits) {
      if (x == null || isNaN(x)) return '–';
      var s = fmt.money(x, digits);
      return x > 0 && nonZero(s) ? '+' + s : s;
    },
    // 大数字缩写: 1.2 万。先按要显示的位数四舍五入, 再定单位: 9999.7 → 1.0 万(不是 10,000), 9999.96 万 → 1.00 亿
    compact: function (x) {
      if (x == null || isNaN(x)) return '–';
      if (Math.abs(x) < 1e-9) return '0';
      var a = Math.abs(x), body;
      var r = +a.toFixed(a >= 100 ? 0 : 2);
      if (r < 1e4) body = group(r, r >= 100 || Math.abs(r - Math.round(r)) < 1e-9 ? 0 : 2);
      else {
        var w = a / 1e4, dw = w >= 100 ? 0 : 1, rw = +w.toFixed(dw);
        if (rw >= 100 && dw === 1) { dw = 0; rw = +w.toFixed(0); }
        body = rw < 1e4 ? rw.toFixed(dw) + ' 万' : (a / 1e8).toFixed(2) + ' 亿';
      }
      return (x < 0 && nonZero(body) ? '-' : '') + body;
    },
    // a 占 b 多少(胜率、收益率 ……), 取整。不到 100% 的不写成 100%(299 胜 1 负写 99.6%), 不是 0 的不写成 0%。
    // 差不到万分之一个百分点的不算差: 份数、金额是分开加起来的, 全中的比出来可能是 99.99999999999997%
    pct: function (a, b) {
      if (!b || a == null || isNaN(a)) return '–';
      var p = a * 100 / b, t = Math.abs(p), r = Math.round(t);
      if (t > 99 && t < 100 - 1e-4) r = Math.floor(t * 10 + 1e-6) / 10;
      else if (t > 1e-4 && t < 1) r = Math.round(t * 10) / 10;
      if (!r) return p > 1e-4 ? '<0.1%' : '0%';
      return (p < 0 ? '-' : '') + r + '%';
    },
    shares: function (x) {
      if (x == null || isNaN(x)) return '–';
      var s = group(x, Math.abs(x) >= 100 ? 0 : 2);
      return (x < 0 && nonZero(s) ? '-' : '') + s;
    },
    // 文件大小: "430 MB"、"4.31 GB"
    bytes: function (b) {
      if (b == null || isNaN(b)) return '–';
      return b >= 1073741824 ? (b / 1073741824).toFixed(2) + ' GB' : Math.floor(b / 1048576) + ' MB';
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
    // 一轮的起止时间: 收盘不在开盘那一天的(日涨跌、外汇周一那轮 72 小时……)收盘也写上日期; 正好零点收盘的不算跨天
    range: function (start, end, withDate) {
      var a = PB.zoned(start), b = PB.zoned(end - 1);
      var sameDay = a.y === b.y && a.mo === b.mo && a.d === b.d;
      return PB.fmt.time(start, withDate) + ' – ' + PB.fmt.time(end, !sameDay);
    },
    dur: function (secs) {
      secs = Math.abs(Math.round(secs));
      if (secs < 10) return secs + ' 秒';
      if (secs < 90) return secs + ' 秒';
      if (secs < 5400) return Math.round(secs / 60) + ' 分';
      if (secs < 172800) return (secs / 3600).toFixed(1).replace(/\.0$/, '') + ' 小时';
      return Math.round(secs / 86400) + ' 天';
    },
    // 精确时长(保留分+秒, 用于买入点时间与距收盘)
    span: function (secs) {
      if (secs == null || isNaN(secs)) return '–';
      var s = Math.abs(Math.round(secs));
      if (s < 60) return s + ' 秒';
      if (s < 3600) {
        var m = Math.floor(s / 60), r = s % 60;
        return r ? m + ' 分 ' + r + ' 秒' : m + ' 分';
      }
      if (s < 86400) {
        var hr = Math.floor(s / 3600), mm = Math.floor((s % 3600) / 60);
        return mm ? hr + ' 小时 ' + mm + ' 分' : hr + ' 小时';
      }
      var d = Math.floor(s / 86400), hh = Math.floor((s % 86400) / 3600);
      return hh ? d + ' 天 ' + hh + ' 小时' : d + ' 天';
    },
    // 相对开盘时刻的时间(负 = 开盘前, 正 = 开盘后)
    rel: function (dt) {
      if (dt == null || isNaN(dt)) return '–';
      var s = Math.round(dt);
      if (s === 0) return '开盘时刻';
      return s < 0 ? '开盘前 ' + fmt.span(-s) : '+' + fmt.span(s);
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
    // 最早能选的一天: 涨跌市场都在这以后。年份打到一半会出现 0002 年, 这种不算
    first: '2020-01-01',
    valid: function (s) {
      if (!/^\d{4}-\d{2}-\d{2}$/.test(s || '') || s < PB.dates.first) return false;
      var t = Date.parse(s + 'T00:00:00Z');
      return !isNaN(t) && new Date(t).toISOString().slice(0, 10) === s;   // 2 月 31 日有的浏览器会当成 3 月 3 日
    },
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
  PB.wk = Object.create(null);
  // 只往对象 / 对象数组里走: 逐笔成交那种"数组的数组"、数字数组整个跳过(大页面不用一个个元素看)
  function collectKinds(v, depth) {
    if (!v || typeof v !== 'object' || depth > 6) return;
    if (Array.isArray(v)) {
      var first = null;
      for (var j = 0; j < v.length && first == null; j++) first = v[j];
      if (!first || typeof first !== 'object' || Array.isArray(first)) return;
      for (var i = 0; i < v.length; i++) collectKinds(v[i], depth + 1);
      return;
    }
    if (v.wk && typeof v.wallet === 'string') PB.wk[v.wallet] = v.wk;
    for (var k in v) if (v[k] && typeof v[k] === 'object') collectKinds(v[k], depth + 1);
  }

  // 请求是被我们自己取消的(换页了): 不算出错, 不用提示
  PB.aborted = function (e) { return !!e && e.name === 'AbortError'; };

  // 出错时说人话; status: HTTP 状态码, 0 = 没连上 / 等太久
  function apiError(msg, status) { var e = new Error(msg); e.status = status; return e; }
  // 是"填的东西不对"(找不到这个地址、日期不对 ……), 不是服务器忙、网络断: 这种再试也一样
  PB.badAsk = function (e) { return !!e && e.status >= 400 && e.status < 500 && e.status !== 408 && e.status !== 429; };

  // 取数据。opts.signal: 换页时取消还没回来的请求(app.js 每画一页给一个); opts.wait: 最多等几秒(默认 60), 网络半通不通时不会一直转圈
  PB.api = function (path, opts) {
    opts = opts || {};
    var method = opts.method || 'GET';
    var init = { method: method, headers: {}, credentials: 'same-origin' };
    // 改东西的请求一律发 JSON(后台要求 Content-Type: application/json)
    if (opts.body !== undefined || method !== 'GET') { init.body = JSON.stringify(opts.body === undefined ? {} : opts.body); init.headers['Content-Type'] = 'application/json'; }
    var wait = opts.wait || 60, late = false, timer = 0, giveUp = null;
    if (typeof AbortController !== 'undefined') {
      var ctl = new AbortController();
      giveUp = function () { ctl.abort(); };
      if (opts.signal) { if (opts.signal.aborted) giveUp(); else opts.signal.addEventListener('abort', giveUp); }
      init.signal = ctl.signal;
      timer = setTimeout(function () { late = true; giveUp(); }, wait * 1000);
    }
    function done() { clearTimeout(timer); if (opts.signal && giveUp) opts.signal.removeEventListener('abort', giveUp); }
    return fetch(path, init).then(function (r) {
      // 登录过期: 把正在看的页面(# 后面那段)带过去, 登录后回到这一页
      if (r.status === 401) { window.location.href = '/login' + window.location.hash; throw apiError('需要登录', 401); }
      var notJson = false;
      return r.json().catch(function (e) { if (PB.aborted(e)) throw e; notJson = true; return { error: '接口返回的不是 JSON (HTTP ' + r.status + ')' }; }).then(function (j) {
        // 部署、重启时前面的代理回的不是我们的 JSON
        if (r.status >= 502 && r.status <= 504 && (!j || !j.error || notJson)) throw apiError('看板可能正在重启或更新, 一般一两分钟就好', r.status);
        if (!r.ok || (j && j.error)) throw apiError((j && j.error) || ('HTTP ' + r.status), r.status);
        collectKinds(j, 0);
        return j;
      });
    }).then(function (j) { done(); return j; }, function (e) {
      done();
      if (late) throw apiError('等了 ' + wait + ' 秒没有回应', 0);
      if (PB.aborted(e) || e.status != null) throw e;
      throw apiError('连不上看板服务', 0);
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
    var ok = false;
    try { ok = document.execCommand('copy'); } catch (e) { /* 当没复制上 */ }
    document.body.removeChild(t);
    return ok ? Promise.resolve() : Promise.reject(new Error('没复制上'));
  };
  // 复制完说一声; 浏览器不让写剪贴板的也说
  PB.copyTell = function (text, done) {
    PB.copy(text).then(function () { PB.toast(done); }, function () {
      PB.toast(text.length <= 60 ? '没复制上, 请手动复制: ' + text : '没复制上: 浏览器不让写剪贴板', true);
    });
  };

  PB.toast = function (msg, bad) {
    var box = document.getElementById('toast');
    if (!box) return;
    var el = h('div.toast' + (bad ? '.bad' : ''), msg);
    // 一样的话不叠; 连着点很多下, 最多留最近三条, 免得挡住下面的表
    Array.prototype.forEach.call(box.querySelectorAll('.toast'), function (x) { if (x.textContent === el.textContent) box.removeChild(x); });
    while (box.children.length > 2) box.removeChild(box.firstChild);
    box.appendChild(el);
    // 出错的、字多的多留一会儿, 来得及看完
    var ms = Math.min(9000, Math.max(bad ? 4500 : 2600, el.textContent.length * 130));
    setTimeout(function () { el.classList.add('out'); }, ms);
    setTimeout(function () { if (el.parentNode) el.parentNode.removeChild(el); }, ms + 600);
  };
})();
