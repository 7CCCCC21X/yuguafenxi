// 应用外壳: 顶栏(市场、日期范围)、导航、路由、后台有新数据时自动刷新。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  PB.remarks = {};
  PB.watched = {};

  var NAV = [
    { view: 'board', label: '排行榜' },
    { view: 'all', label: '全部市场' },
    { view: 'address', label: '地址' },
    { view: 'versus', label: '对手方' },
    { view: 'rounds', label: '轮次复盘' },
    { view: 'watch', label: '观察列表' },
    { view: 'help', label: '说明' }
  ];
  var SPANS = [1, 3, 7, 14, 30];

  // 当前状态: 视图、参数、市场、日期(end 为空表示"今天", 跨过零点自动跟着走)
  var route = { view: 'board', arg: '', params: {} };
  var span = { end: null, days: 1 };
  var market = null;
  var lastParams = {};
  var nodes = {};
  var token = 0;
  var lastVersion = null;
  var current = null;   // {view, key}
  var theme = PB.store.get('theme', 'auto');

  function applyTheme() {
    if (theme === 'auto') document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme', theme);
  }

  PB.hasMarket = function (key) { return PB.meta.markets.some(function (m) { return m.key === key; }); };
  PB.dayOf = function (ts) { var z = PB.zoned(ts); return z.y + '-' + PB.pad(z.mo) + '-' + PB.pad(z.d); };

  // ---------- 地址栏 ----------
  function parseHash() {
    var text = (window.location.hash || '').replace(/^#\/?/, ''), query = '';
    var i = text.indexOf('?');
    if (i >= 0) { query = text.slice(i + 1); text = text.slice(0, i); }
    var parts = text.split('/').filter(Boolean);
    var out = { view: PB.views[parts[0]] ? parts[0] : 'board', arg: parts[1] ? decodeURIComponent(parts[1]) : '', params: {}, end: null, days: 1, market: null };
    query.split('&').forEach(function (pair) {
      if (!pair) return;
      var kv = pair.split('='), k = kv[0], v = '';
      try { v = decodeURIComponent((kv.slice(1).join('=') || '').replace(/\+/g, ' ')); } catch (e) { return; }
      if (k === 'end') { if (PB.dates.valid(v)) out.end = v; }
      else if (k === 'days') { if (SPANS.indexOf(+v) >= 0) out.days = +v; }
      else if (k === 'market') { if (PB.hasMarket(v)) out.market = v; }
      else if (/^[a-z]{1,8}$/.test(k) && v.length <= 100) out.params[k] = v;
    });
    return out;
  }
  function hashFor(view, arg, params, opts) {
    opts = opts || {};
    var q = [];
    var m = opts.market || market;
    if (m && m !== PB.meta.markets[0].key) q.push('market=' + m);
    var end = opts.end !== undefined ? opts.end : span.end;
    var days = opts.days || span.days;
    if (end && end !== PB.meta.today) q.push('end=' + end);
    if (days !== 1) q.push('days=' + days);
    Object.keys(params || {}).forEach(function (k) {
      if (params[k] !== '' && params[k] != null) q.push(k + '=' + encodeURIComponent(params[k]));
    });
    return '#/' + view + (arg ? '/' + encodeURIComponent(arg) : '') + (q.length ? '?' + q.join('&') : '');
  }
  PB.link = function (view, arg, opts) {
    opts = opts || {};
    return hashFor(view, arg, opts.params || {}, { market: opts.market, end: opts.end, days: opts.days });
  };
  function writeHash(replace) {
    var hash = hashFor(route.view, route.arg, route.params);
    if (window.location.hash === hash) return;
    if (replace) history.replaceState(null, '', hash); else window.location.hash = hash;
  }

  PB.go = function (view, arg, params) {
    if (route.view !== view && PB.views[route.view] && PB.views[route.view].keepsParams) lastParams[route.view] = route.params;
    route = { view: view, arg: arg || '', params: params || (PB.views[view] && PB.views[view].keepsParams ? (lastParams[view] || {}) : {}) };
    writeHash(false);
    render();
    window.scrollTo(0, 0);
  };
  // 页面自己的参数(筛选之类): 只改地址栏, 不重画; redraw=true 时重画
  PB.setParams = function (patch, redraw) {
    Object.keys(patch).forEach(function (k) { route.params[k] = patch[k]; });
    writeHash(true);
    if (redraw) render(true);
  };
  PB.replaceArg = function (arg) { route.arg = arg; writeHash(true); };
  PB.setSpan = function (end, days) {
    span.end = end && end !== PB.meta.today ? end : null;
    span.days = days || 1;
    writeHash(false);
    drawHeader();
    render();
  };
  PB.setMarketQuiet = function (m) { market = m; drawHeader(); };
  PB.refresh = function () { render(true); };

  PB.reloadLists = function () {
    return Promise.all([PB.api('/api/remarks'), PB.api('/api/watch?days=1')]).then(function (x) {
      PB.remarks = x[0] || {};
      PB.watched = {};
      (x[1].rows || []).forEach(function (r) { PB.watched[r.wallet] = true; });
    }).catch(function () { /* 不影响看数据 */ });
  };

  // ---------- 顶栏 ----------
  function drawHeader() {
    var top = nodes.top;
    top.innerHTML = '';
    var groups = {};
    PB.meta.markets.forEach(function (m) { (groups[m.group] = groups[m.group] || []).push(m); });
    var sel = h('select.market', { 'aria-label': '市场', onchange: function () {
      market = sel.value;
      PB.store.set('market', market);
      // 单轮页换市场: 去那一天的轮次
      if (route.view === 'round') route = { view: 'rounds', arg: '', params: {} };
      writeHash(false); render();
    } }, Object.keys(groups).map(function (g) {
      return h('optgroup', { label: g }, groups[g].map(function (m) { return h('option', { value: m.key, selected: m.key === market }, m.label); }));
    }));
    var endVal = span.end || PB.meta.today;
    var date = h('input.date', { type: 'date', value: endVal, max: PB.meta.today, onchange: function () { if (PB.dates.valid(date.value)) PB.setSpan(date.value, span.days); } });
    var spans = h('div.seg.spans', SPANS.map(function (n) {
      return h('button' + (n === span.days ? '.on' : ''), { type: 'button', onclick: function () { PB.setSpan(span.end, n); } }, n === 1 ? '当天' : '近 ' + n + ' 天');
    }));
    var prev = h('button.icon', { type: 'button', title: '前一天 (←)', onclick: function () { PB.setSpan(PB.dates.add(endVal, -1), span.days); } }, '‹');
    var next = h('button.icon', { type: 'button', title: '后一天 (→)', disabled: endVal >= PB.meta.today, onclick: function () { PB.setSpan(PB.dates.add(endVal, 1), span.days); } }, '›');
    var today = endVal !== PB.meta.today ? h('button.small', { type: 'button', onclick: function () { PB.setSpan(null, span.days); } }, '回到今天') : null;
    var themeBtn = h('button.icon', { type: 'button', title: '浅色 / 深色', onclick: function () {
      var dark = theme === 'dark' || (theme === 'auto' && window.matchMedia('(prefers-color-scheme: dark)').matches);
      theme = dark ? 'light' : 'dark'; PB.store.set('theme', theme); applyTheme();
    } }, '◐');
    top.appendChild(h('div.topbar',
      h('a.brand', { href: '#/board' }, h('b', 'Poly'), ' 盈亏看板'),
      sel,
      h('div.datebox', prev, date, next, today),
      spans,
      h('span.grow'),
      nodes.sync = h('span.sync', ''),
      themeBtn,
      PB.meta.auth ? h('a.small.button', { href: '/logout' }, '退出') : null));
    var nav = h('nav.nav', NAV.map(function (n, i) {
      return h('a' + (route.view === n.view || (route.view === 'round' && n.view === 'rounds') ? '.on' : ''), {
        href: '#/' + n.view, title: '快捷键 ' + (i + 1), onclick: function (e) { e.preventDefault(); PB.go(n.view); }
      }, n.label);
    }));
    top.appendChild(nav);
  }

  function ctx() {
    var end = span.end || PB.meta.today;
    return { view: route.view, arg: route.arg, params: route.params, market: market, end: end, days: span.days, d1: PB.dates.add(end, -(span.days - 1)), d2: end };
  }

  // ---------- 画页面 ----------
  function render(quiet) {
    var my = ++token;
    var v = PB.views[route.view];
    var c = ctx();
    drawHeaderNav();
    document.title = v.title + ' · Poly 盈亏看板';
    var main = nodes.main;
    if (!quiet) { main.innerHTML = ''; main.appendChild(h('p.loading', '加载中 ……')); }
    var key = JSON.stringify([route.view, route.arg, c.market, c.end, c.days, route.view === 'all' ? route.params.a : '']);
    var started = Date.now();
    Promise.resolve(v.load(c)).then(function (data) {
      if (my !== token) return;
      var box = h('div.view');
      try { v.render(c, data, box); } catch (e) { console.error(e); box.appendChild(PB.ui.error(e)); }
      var y = window.scrollY;
      main.innerHTML = '';
      main.appendChild(box);
      if (quiet) window.scrollTo(0, y);
      current = { key: key, at: Date.now(), took: Date.now() - started };
    }).catch(function (e) {
      if (my !== token) return;
      main.innerHTML = '';
      main.appendChild(PB.ui.error(e));
    });
  }
  function drawHeaderNav() {
    if (!nodes.top) return;
    var links = nodes.top.querySelectorAll('nav.nav a');
    NAV.forEach(function (n, i) {
      if (!links[i]) return;
      links[i].classList.toggle('on', route.view === n.view || (route.view === 'round' && n.view === 'rounds'));
    });
  }

  // ---------- 后台状态 / 自动刷新 ----------
  function poll() {
    var c = ctx();
    PB.api('/api/status?' + PB.qs({ market: c.market, end: c.end, days: c.days })).then(function (s) {
      var e = s.engine, p = s.progress;
      if (nodes.sync) {
        nodes.sync.textContent = e.busy ? '同步中 · ' + (e.task || '') : (p.fetched < p.resolved ? '等待同步' : '已是最新');
        nodes.sync.className = 'sync' + (e.busy ? ' busy' : '') + (e.last_error && Date.now() / 1000 - e.last_error_at < 120 ? ' bad' : '');
        nodes.sync.title = e.last_error ? '最近一次出错: ' + e.last_error : '';
      }
      // 跨过零点: 今天变了
      PB.api('/api/meta').then(function (m) { if (m.today !== PB.meta.today) { PB.meta.today = m.today; drawHeader(); } });
      if (lastVersion !== null && s.data_version !== lastVersion && current && ['board', 'all', 'address', 'versus', 'rounds', 'watch'].indexOf(route.view) >= 0) {
        // 别在用户刚打开时刷; 大页面不要刷太勤
        if (Date.now() - current.at > Math.max(8000, current.took * 4)) render(true);
      }
      lastVersion = s.data_version;
    }).catch(function () { if (nodes.sync) { nodes.sync.textContent = '连不上看板服务'; nodes.sync.className = 'sync bad'; } });
  }

  function onKey(e) {
    if (e.target.closest('input,select,textarea') || e.metaKey || e.ctrlKey || e.altKey) return;
    var n = +e.key;
    if (n >= 1 && n <= NAV.length) { PB.go(NAV[n - 1].view); return; }
    var end = span.end || PB.meta.today;
    if (e.key === 'ArrowLeft') PB.setSpan(PB.dates.add(end, -1), span.days);
    else if (e.key === 'ArrowRight' && end < PB.meta.today) PB.setSpan(PB.dates.add(end, 1), span.days);
    else if (e.key === '/') { var s = document.querySelector('input.search'); if (s) { e.preventDefault(); s.focus(); } }
  }

  function start() {
    applyTheme();
    nodes.top = document.getElementById('top');
    nodes.main = document.getElementById('main');
    PB.api('/api/meta').then(function (meta) {
      PB.meta = meta;
      PB.setZone(meta.tz);
      var parsed = parseHash();
      market = parsed.market || (PB.hasMarket(PB.store.get('market', '')) ? PB.store.get('market', '') : meta.markets[0].key);
      route = { view: parsed.view, arg: parsed.arg, params: parsed.params };
      span = { end: parsed.end && parsed.end < meta.today ? parsed.end : null, days: parsed.days };
      drawHeader();
      return PB.reloadLists();
    }).then(function () {
      render();
      window.addEventListener('hashchange', function () {
        var p = parseHash();
        var hash = hashFor(route.view, route.arg, route.params);
        if (window.location.hash === hash) return;
        route = { view: p.view, arg: p.arg, params: p.params };
        span = { end: p.end && p.end < PB.meta.today ? p.end : null, days: p.days };
        if (p.market) market = p.market; else market = PB.meta.markets[0].key;
        drawHeader();
        render();
      });
      document.addEventListener('keydown', onKey);
      setInterval(poll, 6000);
      poll();
    }).catch(function (e) {
      nodes.main.innerHTML = '';
      nodes.main.appendChild(PB.ui.error(e));
    });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
