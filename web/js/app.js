// 应用外壳: 顶栏(市场、日期范围)、导航、路由、后台有新数据时自动刷新。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  PB.remarks = Object.create(null);
  PB.watched = Object.create(null);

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
  var current = null;   // 当前画着的页: {key, at, took, stamp}
  var failed = null;    // 没打开的页: {key, at}, 连上以后自动再打开
  // 返回时接着看: 每个地址栏位置的滚动高度; 最近取过的数据(60 秒内返回直接用, 不再等加载)
  var scrollMemo = {};
  var dataCache = {}, cacheOrder = [];
  var lastInteract = 0;
  var AUTO = ['board', 'all', 'address', 'versus', 'rounds', 'watch'];
  // 换页时取消上一页还没回来的请求(按住方向键连换几天时, 不用等前面几天的大请求); loading: 有一页正在取
  var pageCtrl = null, navCtrl = null, navKey = null, loading = false, cleanups = [];
  PB.onCleanup = function (fn) { if (typeof fn === 'function') cleanups.push(fn); };
  function runCleanups() {
    var list = cleanups; cleanups = [];
    list.forEach(function (fn) { try { fn(); } catch (e) { /* ignore */ } });
  }
  var polling = 0, metaAt = 0;   // polling: 上一次问状态的时间(还没回来), 0 = 没有在问
  var lastSync = { text: '', cls: 'sync', title: '' };
  PB.tableMem = {};
  PB.roundNav = null;
  if ('scrollRestoration' in history) history.scrollRestoration = 'manual';
  var theme = PB.store.get('theme', 'auto');

  function applyTheme() {
    if (theme === 'auto') document.documentElement.removeAttribute('data-theme');
    else document.documentElement.setAttribute('data-theme', theme);
  }

  PB.hasMarket = function (key) { return PB.meta.markets.some(function (m) { return m.key === key; }); };
  PB.dayOf = function (ts) { var z = PB.zoned(ts); return z.y + '-' + PB.pad(z.mo) + '-' + PB.pad(z.d); };

  // 最近查看过的地址(最多 8 个, 用于空地址页/空对手方页快速进入)
  PB.recentWallets = function () {
    var list = PB.store.get('recentWallets', []);
    return Array.isArray(list) ? list.filter(function (x) { return x && typeof x.wallet === 'string'; }) : [];
  };
  PB.rememberWallet = function (wallet, name) {
    if (!wallet || !/^0x[0-9a-f]{40}$/i.test(wallet)) return;
    var w = wallet.toLowerCase();
    var list = PB.recentWallets().filter(function (x) { return x.wallet !== w; });
    list.unshift({ wallet: w, name: name || '' });
    if (list.length > 8) list.length = 8;
    PB.store.set('recentWallets', list);
  };
  PB.clearRecentWallets = function () { PB.store.set('recentWallets', []); };

  // 测量顶栏高度给吸顶表头用; 检查每个表格是否需要横向滚动(不溢出时启用吸顶表头)
  function syncTopHeight() {
    if (!nodes.top) return;
    var hPx = window.innerWidth <= 640 ? 0 : Math.ceil(nodes.top.offsetHeight || 0);
    document.documentElement.style.setProperty('--top-h', hPx + 'px');
  }
  PB.syncTableFits = function () {
    if (!nodes.main) return;
    var wraps = nodes.main.querySelectorAll('.tablewrap');
    var wide = window.innerWidth > 640;
    for (var i = 0; i < wraps.length; i++) {
      var w = wraps[i];
      w.classList.remove('fits');
      if (wide && w.clientWidth > 0 && w.scrollWidth <= w.clientWidth + 1) w.classList.add('fits');
    }
  };
  function syncTopBtn() {
    if (!nodes.topBtn) return;
    var show = window.scrollY > 500;
    nodes.topBtn.classList.toggle('on', show);
    nodes.topBtn.classList.toggle('above', !!(nodes.stale && nodes.stale.classList.contains('on')));
  }

  // ---------- 地址栏 ----------
  function parseHash() {
    var text = (window.location.hash || '').replace(/^#\/?/, ''), query = '';
    var i = text.indexOf('?');
    if (i >= 0) { query = text.slice(i + 1); text = text.slice(0, i); }
    var parts = text.split('/').filter(Boolean);
    var arg = '';
    if (parts[1]) {
      try { arg = decodeURIComponent(parts[1]); } catch (e) { arg = ''; }
    }
    var view = parts[0] && Object.prototype.hasOwnProperty.call(PB.views, parts[0]) ? parts[0] : 'board';
    var out = { view: view, arg: arg, params: {}, end: null, days: 1, market: null, badMarket: '' };
    query.split('&').forEach(function (pair) {
      if (!pair) return;
      var kv = pair.split('='), k = kv[0], v = '';
      try { v = decodeURIComponent((kv.slice(1).join('=') || '').replace(/\+/g, ' ')); } catch (e) { return; }
      if (k === 'end') { if (PB.dates.valid(v)) out.end = v; }
      else if (k === 'days') { if (SPANS.indexOf(+v) >= 0) out.days = +v; }
      else if (k === 'market') { if (PB.hasMarket(v)) out.market = v; else if (v) out.badMarket = v; }
      else if (/^[a-z]{1,8}$/.test(k) && v.length <= 100) out.params[k] = v;
    });
    return out;
  }
  function hashFor(view, arg, params, opts) {
    opts = opts || {};
    var q = [];
    var m = opts.market || market;
    // 市场永远写进链接: 分享、收藏的链接在谁那儿打开都是同一个市场
    if (m) q.push('market=' + m);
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
    // Safari 30 秒内改地址栏超过 100 次会抛 SecurityError: 改不了就算了, 页面照画
    try {
      if (replace) history.replaceState(null, '', hash); else window.location.hash = hash;
    } catch (e) { /* 限频 */ }
  }

  // 在「地址」和「对手方」之间切顶部导航时自动带入当前地址
  function navTargetArg(view) {
    if (route.arg && (route.view === 'address' || route.view === 'versus') && (view === 'address' || view === 'versus')) {
      return route.arg;
    }
    return '';
  }

  var pendingScroll = null;
  PB.restoreScroll = function () {
    if (pendingScroll == null) return;
    var y = pendingScroll;
    requestAnimationFrame(function () {
      if (pendingScroll == null) return;
      window.scrollTo(0, y);
      if (Math.abs(window.scrollY - y) <= 4 || document.documentElement.scrollHeight - window.innerHeight >= y) {
        pendingScroll = null;
      }
    });
  };
  // 页面参数都存成文字, 和从地址栏读回来的一样: 页面拿它和文字比, 存成数字的重画一次就认不出来了
  function asText(params) {
    var out = {};
    Object.keys(params || {}).forEach(function (k) { out[k] = params[k] == null ? '' : String(params[k]); });
    return out;
  }
  PB.go = function (view, arg, params) {
    scrollMemo[hashFor(route.view, route.arg, route.params)] = window.scrollY;
    pendingScroll = null;
    if (route.view !== view && PB.views[route.view] && PB.views[route.view].keepsParams) lastParams[route.view] = route.params;
    route = { view: view, arg: arg || '', params: asText(params || (PB.views[view] && PB.views[view].keepsParams ? lastParams[view] : null)) };
    writeHash(false);
    render();
    window.scrollTo(0, 0);
  };
  // 页面自己的参数(筛选之类): 只改地址栏, 不重画; redraw=true 时重画(keepCache 时优先复用缓存、保持滚动)
  PB.setParams = function (patch, redraw, keepCache) {
    Object.assign(route.params, asText(patch));
    writeHash(true);
    if (redraw) render(!keepCache, keepCache === 'top' ? 0 : (keepCache ? window.scrollY : null));
  };
  // 页面画的时候把地址栏改成规范的样子(地址转小写、名字换成地址): 表格记忆的 key 跟着改
  PB.replaceArg = function (arg) { route.arg = arg; writeHash(true); PB.ctxKey = ctxKeyOf(ctx()); drawHeaderNav(); };
  PB.setSpan = function (end, days) {
    if (end && end < PB.dates.first) end = PB.dates.first;
    span.end = end && end !== PB.meta.today ? end : null;
    span.days = days || 1;
    writeHash(false);
    drawHeader();
    render();
  };
  // 单轮 / 单轮对手方页发现这一轮是别的市场的: 换过去, 地址栏也写上(刷新、返回还是这个市场), 不重画
  PB.setMarketQuiet = function (m) {
    market = m;
    PB.store.set('market', market);
    quietly();
  };
  // 这一轮不在所选日期里(别人发的链接、用 ←/→ 走到了前一天): 日期跟过去, 再去轮次复盘、排行榜看的就是它那天的; 在里面的不动
  PB.setDayQuiet = function (day) {
    var end = endDay();
    if (day <= end && day >= PB.dates.add(end, -(span.days - 1))) return;
    var to = day < PB.meta.today ? day : null;
    if (to === span.end) return;
    span.end = to;
    quietly();
  };
  function quietly() {
    writeHash(true);
    PB.ctxKey = ctxKeyOf(ctx());
    drawHeader();
  }
  // auto: 页面自己要刷新的(不是你点的), 数据回来时你正忙着就先不换
  PB.refresh = function (auto) { render(true, null, auto === true); };

  // 观察、备注改过了: 重新读名单。页面数据里带着观察、备注的(地址页、单轮、观察列表)作废;
  // 排行榜这些大页面的数据里没有, 画的时候现查名单, 留着不用重新下载
  var LISTS_IN = ['address', 'round', 'watch'];
  PB.reloadLists = function () {
    Object.keys(dataCache).forEach(function (k) { if (LISTS_IN.indexOf(dataCache[k].view) >= 0) delete dataCache[k]; });
    cacheOrder = cacheOrder.filter(function (k) { return dataCache[k]; });
    return Promise.all([PB.api('/api/remarks'), PB.api('/api/watch?brief=1')]).then(function (x) {
      PB.remarks = Object.assign(Object.create(null), x[0] || {});
      PB.watched = Object.create(null);
      (x[1].wallets || []).forEach(function (w) { PB.watched[w] = true; });
    }).catch(function () { /* 不影响看数据 */ });
  };

  // 手机上导航条比屏幕宽: 把当前页那一项滚进来。只动导航条自己(scrollIntoView 会连整页一起滚回顶上)
  function scrollActiveNav() {
    var bar = nodes.top && nodes.top.querySelector('nav.nav'), on = bar && bar.querySelector('a.on');
    if (!on) return;
    var b = bar.getBoundingClientRect(), a = on.getBoundingClientRect();
    if (a.left < b.left) bar.scrollLeft -= b.left - a.left;
    else if (a.right > b.right) bar.scrollLeft += a.right - b.right;
  }

  function applySyncNode() {
    if (!nodes.sync) return;
    nodes.sync.textContent = lastSync.text;
    nodes.sync.className = lastSync.cls;
    nodes.sync.title = lastSync.title;
  }

  // ---------- 顶栏 ----------
  function endDay() { return span.end || PB.meta.today; }
  // 只看一轮的页面(单轮、单轮的对手方): 选日期、选几天都不起作用
  function oneRound() { return route.view === 'round' || (route.view === 'versus' && !!route.params.r); }

  // 颜色: 跟随系统 → 和系统相反的那种 → 另一种 → 跟随系统
  var THEMES = { auto: '跟随系统', light: '浅色', dark: '深色' };
  function nextTheme() {
    var dark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    var order = dark ? ['auto', 'light', 'dark'] : ['auto', 'dark', 'light'];
    return order[(order.indexOf(theme) + 1) % 3];
  }

  // 只建一次, 之后 drawHeader 就地改: 换日期、换市场时, 正在用的按钮、日期框不会失去焦点
  function buildHeader() {
    var groups = {};
    PB.meta.markets.forEach(function (m) { (groups[m.group] = groups[m.group] || []).push(m); });
    var sel = nodes.marketSel = h('select.market', {
      'aria-label': '市场',
      onchange: function () {
        market = sel.value;
        PB.store.set('market', market);
        // 单轮页换市场: 去那一天的轮次; 单轮的对手方换市场: 那一轮不是新市场的, 改看所选日期的
        // 选中的那一段连涨 / 连跌也是原来那个市场的
        if (route.view === 'round') route = { view: 'rounds', arg: '', params: {} };
        else route = { view: route.view, arg: route.arg, params: Object.assign({}, route.params, { r: '', run: '' }) };
        writeHash(false); drawHeader(); render();
      }
    }, Object.keys(groups).map(function (g) {
      return h('optgroup', { label: g }, groups[g].map(function (m) { return h('option', { value: m.key }, m.label); }));
    }));
    // 日期框: 在日历里点的马上换; 用键盘打的等按回车、或者离开日期框才换(每打一位浏览器都报一次"改了", 年份还没打完)。
    // 打了几位又去日历里点的也算点的: 打字报的"改了"紧跟着按键
    var keyAt = 0;
    var date = nodes.date = h('input.date', {
      type: 'date', min: PB.dates.first, 'aria-label': '日期',
      onkeydown: function (e) {
        if (e.key === 'Enter') { e.preventDefault(); pickDate(); }
        else if (e.key === 'Escape') { nodes.dateTyping = false; date.value = endDay(); }
        else if (!e.altKey && /^(\d|Backspace|Delete|ArrowUp|ArrowDown)$/.test(e.key)) { nodes.dateTyping = true; keyAt = Date.now(); }
      },
      onchange: function () { if (!nodes.dateTyping || Date.now() - keyAt > 300) pickDate(); },
      onblur: function () { if (nodes.dateTyping) pickDate(); }
    });
    function pickDate() {
      var v = date.value;
      nodes.dateTyping = false;
      if (v === endDay()) return;
      if (PB.dates.valid(v) && v <= PB.meta.today) { PB.setSpan(v, span.days); return; }
      date.value = endDay();
      PB.toast(v > PB.meta.today ? '还没到 ' + v : '日期没填对, 还是看 ' + endDay(), true);
    }
    nodes.prev = h('button.icon', { type: 'button', title: '前一天 (←)', 'aria-label': '前一天', onclick: function () { PB.setSpan(PB.dates.add(endDay(), -1), span.days); } }, '‹');
    nodes.next = h('button.icon', { type: 'button', title: '后一天 (→)', 'aria-label': '后一天', onclick: function () { PB.setSpan(PB.dates.add(endDay(), 1), span.days); } }, '›');
    nodes.today = h('button.small', { type: 'button', onclick: function () { PB.setSpan(null, span.days); } }, '回到今天');
    nodes.datebox = h('div.datebox', nodes.prev, date, nodes.next, nodes.today);
    nodes.spans = h('div.seg.spans', SPANS.map(function (n) {
      return h('button', { type: 'button', onclick: function () { PB.setSpan(span.end, n); } }, n === 1 ? '当天' : '近 ' + n + ' 天');
    }));
    var themeBtn = h('button.icon', { type: 'button', 'aria-label': '颜色', onclick: function () {
      theme = nextTheme();
      PB.store.set('theme', theme);
      applyTheme();
      nameTheme();
      PB.toast('颜色: ' + THEMES[theme]);
    } }, '◐');
    function nameTheme() { themeBtn.title = '颜色: ' + (THEMES[theme] || THEMES.auto) + ' (点一下换成' + THEMES[nextTheme()] + ')'; }
    nameTheme();
    nodes.sync = h('span.sync', '');
    applySyncNode();
    nodes.brand = h('a.brand', { onclick: function (e) { e.preventDefault(); PB.go('board'); } }, h('b', 'Poly'), ' 盈亏看板');   // 点 Logo 回排行榜, 留在当前市场
    nodes.top.innerHTML = '';
    nodes.top.appendChild(h('div.topbar',
      nodes.brand, sel, nodes.datebox, nodes.spans,
      h('span.grow'),
      nodes.sync,
      themeBtn,
      PB.meta.auth ? h('form.logout', { method: 'post', action: '/logout' }, h('button.small', { type: 'submit' }, '退出')) : null));
    nodes.top.appendChild(h('nav.nav', NAV.map(function (n, i) {
      return h('a', { title: '快捷键 ' + (i + 1), onclick: function (e) { e.preventDefault(); PB.go(n.view, navTargetArg(n.view)); } }, n.label);
    })));
  }
  function drawHeader() {
    if (!nodes.marketSel) buildHeader();
    var end = endDay();
    nodes.marketSel.value = market;
    nodes.date.max = PB.meta.today;
    if (!nodes.dateTyping && nodes.date.value !== end) nodes.date.value = end;
    nodes.prev.disabled = end <= PB.dates.first;
    nodes.next.disabled = end >= PB.meta.today;
    nodes.today.hidden = end === PB.meta.today;
    SPANS.forEach(function (n, i) { nodes.spans.children[i].classList.toggle('on', n === span.days); });
    drawHeaderNav();
    syncTopHeight();
  }

  function ctx() {
    var end = endDay();
    return { view: route.view, arg: route.arg, params: route.params, market: market, end: end, days: span.days, d1: PB.dates.add(end, -(span.days - 1)), d2: end };
  }

  // ---------- 画页面 ----------
  function cacheKey(c) {
    var m = route.view === 'watch' && PB.watchScope ? PB.watchScope(route.params) : (route.params.m || '');
    // 单轮页的 a 只是盯着看哪个地址, 数据是同一份; 全部市场页的 a 要多取一个地址的
    var a = route.view === 'all' ? route.params.a || '' : '';
    return JSON.stringify([route.view, route.arg, c.market, c.end, c.days, a, route.params.r || '', m]);
  }
  // 表格的排序、显示行数按"这一页"记住(views.js 的 ui.table 用)
  function ctxKeyOf(c) { return JSON.stringify([c.view, c.arg, c.market, c.end, c.days]); }
  // 数据"指纹": 这一页的数据变了没有(只看当前市场 / 日期, 后台在补别的不算)
  function stampOf(data) {
    if (!data || data.error) return null;
    if (route.view === 'versus' && route.params.r) return null;   // 单轮的对手方: 结算了就不会再变
    // 轮次复盘还列着没统计的轮次: 列出了新的、结算了也要刷新
    if (data.progress && data.progress.stamp) return route.view === 'rounds' ? { scope: 'r', v: data.progress.rounds_stamp } : { scope: 'm', v: data.progress.stamp };
    var all = data.stamp_all || (data.main && data.main.stamp_all);
    return all ? { scope: 'all', v: all } : null;
  }
  function stampNow(s) {
    var scope = current.stamp.scope, p = s.progress;
    return scope === 'all' ? s.stamp_all : p && (scope === 'r' ? p.rounds_stamp : p.stamp);
  }
  // 后台停更了没有: 页面上"正在拉成交、会自己更新"这类话跟着换(见 views.js 的 ui.whenLive)
  PB.halted = false;
  function setHalted(on) {
    if (PB.halted === on) return;
    PB.halted = on;
    nodes.main.querySelectorAll('.livetext').forEach(function (el) { el.textContent = el.says[on ? 1 : 0]; });
  }
  function isHalted(s) { return (s.engine.notices || []).some(function (n) { return n.level === 'bad'; }); }
  // 盈亏没变、只是又列出了几轮、又结算了几轮: 进度那一行就地换掉, 不用整页重画
  function freshProgress(p) {
    var old = PB.liveProgress;
    if (!p || !old || !old.el.isConnected || JSON.stringify(p) === old.json) return;
    old.el.replaceWith(PB.ui.progress(p, old.label));
  }
  // 标签页标题: 同时开几个标签时, 看得出是哪个市场、哪个地址、哪一天
  function pageTitle(v, c, data) {
    var d = data && !data.error ? data : {}, bits = [v.title], r = d.round;
    if (c.arg && (c.view === 'address' || c.view === 'versus')) {
      var who = d.wallet ? PB.ui.displayName(d.wallet, d.name) || fmt.addr(d.wallet) : /^0x[0-9a-f]{40}$/i.test(c.arg) ? fmt.addr(c.arg) : c.arg;
      bits = c.view === 'address' ? [who] : [who + ' 的对手方'];
    }
    if (r && r.market) bits.unshift(PB.ui.marketLabel(r.market) + ' ' + fmt.range(r.start_ts, r.end_ts, true));
    else if (c.view !== 'help' && c.view !== 'round') {
      if (oneMarket()) bits.push(PB.ui.marketLabel(c.market));
      bits.push(c.d1 === c.d2 || c.view === 'rounds' ? c.d2.slice(5) : c.d1.slice(5) + ' ~ ' + c.d2.slice(5));
    }
    return bits.join(' · ') + ' · Poly 盈亏看板';
  }
  // quiet: 后台刷新(不清空页面、保持滚动位置); scrollTo: 画完滚到哪(返回时用); auto: 页面自己刷新的, 不是你点的
  function render(quiet, scrollTo, auto) {
    var my = ++token;
    var rolled = dayPending;
    if (current) current.held = false;
    dayPending = false;   // 画的就是当前的"今天"
    var v = PB.views[route.view];
    var c = ctx();
    var key = cacheKey(c);
    // 上一页还没回来的请求不要了; 同页只重画时保留 subSignal(避免中止子卡片查询)
    if (pageCtrl) pageCtrl.abort();
    pageCtrl = typeof AbortController !== 'undefined' ? new AbortController() : null;
    if (key !== navKey || !navCtrl) {
      if (navCtrl) navCtrl.abort();
      navCtrl = typeof AbortController !== 'undefined' ? new AbortController() : null;
      navKey = key;
    }
    c.signal = pageCtrl ? pageCtrl.signal : undefined;
    c.subSignal = navCtrl ? navCtrl.signal : undefined;
    c.fresh = !!quiet;   // 刷新: 要最新的, 不用刚取过的
    drawHeaderNav();
    if (!quiet) document.title = pageTitle(v, c);
    var main = nodes.main;
    var hit = !quiet && dataCache[key] && Date.now() - dataCache[key].at < 60000 ? dataCache[key] : null;
    if (!quiet && !hit) {
      PB.charts.hideTip();
      runCleanups();
      main.innerHTML = '';
      main.appendChild(h('div.skel',
        h('div.skel-bar.w40'),
        h('div.skel-grid', h('div.skel-card'), h('div.skel-card'), h('div.skel-card'), h('div.skel-card')),
        h('div.skel-box')));
    }
    var started = Date.now();
    loading = !hit;
    Promise.resolve(hit ? hit.data : v.load(c)).then(function (data) {
      if (my !== token) return;
      loading = false;
      // 自动刷新的数据到了, 可这会儿你刚开始打字、选文字: 先不换, 亮"有新数据", 忙完了再换(见 poll)
      if (auto && userBusy()) {
        if (current) current.held = true;
        dayPending = dayPending || rolled;
        staleChip(true);
        return;
      }
      var at = hit ? hit.at : (data && data.at) || Date.now();
      if (!hit && data && !data.error) {
        dataCache[key] = { data: data, at: at, view: c.view };
        cacheOrder = cacheOrder.filter(function (k) { return k !== key; }).concat([key]);
        // 大页面一份就好几 MB: 只留最近 4 份
        while (cacheOrder.length > 4) delete dataCache[cacheOrder.shift()];
      }
      PB.ctxKey = ctxKeyOf(c);
      PB.tableSeq = 0;
      PB.dataAt = at;
      var box = h('div.view');
      var oldCleanups = cleanups;
      cleanups = [];
      try { v.render(c, data, box); } catch (e) { console.error(e); box.appendChild(PB.ui.error(e)); }
      var y = window.scrollY;
      // 旧页面里的图被换掉时收不到 mouseleave, 悬浮的数值框会一直挂着
      PB.charts.hideTip();
      oldCleanups.forEach(function (fn) { try { fn(); } catch (e) { /* ignore */ } });
      main.innerHTML = '';
      main.appendChild(box);
      requestAnimationFrame(function () { syncTopHeight(); PB.syncTableFits(); });
      if (scrollTo != null) {
        pendingScroll = scrollTo > 0 ? scrollTo : null;
        window.scrollTo(0, scrollTo);
        if (pendingScroll != null) PB.restoreScroll();
      } else if (quiet) {
        window.scrollTo(0, y);
      }
      // 页面画的时候可能改了地址栏(地址转小写、名字换成地址、单轮换市场): 按改过之后的算, 同步缓存键方便返回时命中
      var newKey = cacheKey(ctx());
      navKey = newKey;
      if (!hit && data && !data.error && newKey !== key) {
        dataCache[newKey] = dataCache[key];
        cacheOrder = cacheOrder.filter(function (k) { return k !== newKey; }).concat([newKey]);
        while (cacheOrder.length > 4) delete dataCache[cacheOrder.shift()];
      }
      current = { key: newKey, at: Date.now(), took: hit ? (current ? current.took : 500) : Date.now() - started, stamp: stampOf(data), every: v.every ? v.every(data) : 0 };
      document.title = pageTitle(v, c, data);
      failed = null;
      showNotices({ page: null });
      staleChip(false);
    }).catch(function (e) {
      if (my !== token) return;
      loading = false;
      if (PB.aborted(e)) return;
      var why = (e && e.message) || String(e);
      // 后台刷新没成功: 原来的内容留着, 说清楚是几点的数据, 过一会儿自动再试
      if (quiet && current && current.key === key) {
        current.at = Date.now();
        current.retry = true;
        showNotices({ page: { key: 'refresh', level: 'bad', text: '刚才没刷新成功(' + why + '), 页面上还是 ' + fmt.time(PB.dataAt / 1000, false, true) + ' 的数据, 会自动再试。' } });
        return;
      }
      failed = PB.badAsk(e) ? null : { key: key, at: Date.now() };
      showNotices({ page: null });
      runCleanups();
      main.innerHTML = '';
      main.appendChild(h('div.card', PB.ui.error(e),
        h('p', h('button.primary', { type: 'button', onclick: function () { render(); } }, '再试一次'),
          failed ? h('span.muted', ' 连上以后会自动打开') : null)));
    });
  }
  // 顶栏下面的提示条: 连不上看板(link)、这一页没刷新成功(page)、后台给的(server: 停更、磁盘快满、接口要停用 ……)
  var notices = { link: null, page: null, server: [] };
  function showNotices(patch) {
    Object.assign(notices, patch);
    // 连不上看板时, 没刷新成功是一回事, 不用说两遍
    drawNotices([notices.link || notices.page].concat(notices.server).filter(Boolean));
  }
  // 提醒类的点"知道了"一天内不再出现, 停更这类关不掉
  var noticeKey = '[]';
  function drawNotices(list) {
    if (!nodes.notices) return;
    var seen = PB.store.get('noticeSeen', {}) || {}, now = Date.now();
    var show = list.filter(function (n) { return n.level === 'bad' || !(now - (seen[n.key] || 0) < 86400000); });
    var key = JSON.stringify(show);
    if (key === noticeKey) return;
    noticeKey = key;
    nodes.notices.innerHTML = '';
    show.forEach(function (n) {
      nodes.notices.appendChild(h('div.notice.' + (n.level === 'bad' ? 'bad' : 'warn'), h('span.grow', n.text),
        n.level === 'bad' ? null : h('button.small', { type: 'button', onclick: function () {
          var keep = {};
          Object.keys(seen).forEach(function (t) { if (now - seen[t] < 86400000) keep[t] = seen[t]; });
          keep[n.key] = Date.now();
          PB.store.set('noticeSeen', keep);
          drawNotices(list);
        } }, '知道了')));
    });
  }
  function drawHeaderNav() {
    if (!nodes.marketSel) return;
    var isAll = route.view === 'all';
    nodes.marketSel.disabled = isAll;
    nodes.marketSel.title = isAll ? '全部市场视图下无需选择单个市场' : '切换市场';
    nodes.datebox.hidden = nodes.spans.hidden = oneRound();
    nodes.brand.setAttribute('href', hashFor('board', '', {}));
    var links = nodes.top.querySelectorAll('nav.nav a');
    NAV.forEach(function (n, i) {
      if (!links[i]) return;
      links[i].classList.toggle('on', route.view === n.view || (route.view === 'round' && n.view === 'rounds'));
      links[i].setAttribute('href', hashFor(n.view, navTargetArg(n.view), {}));
    });
    scrollActiveNav();
  }

  // ---------- 后台状态 / 自动刷新 ----------
  // 用户正在操作(文本输入、刚点过、选中了文字、开了弹窗)时不重画, 先亮"有新数据"按钮; 下拉/勾选框失焦后不永久锁死自动刷新
  PB.busy = userBusy;
  function userBusy() {
    // 鼠标在名字旁边的小条上也算: 这时换掉表格, 小条没了, 点下去就点到底下那一行
    if (document.querySelector('.modal-bg, .whobar:hover')) return true;
    var ae = document.activeElement;
    // 顶栏不跟着页面重画, 光标停在日期框里不碍事
    if (ae && nodes.main.contains(ae)) {
      if (ae.tagName === 'TEXTAREA') return true;
      if (ae.tagName === 'INPUT' && !/^(checkbox|radio|button|submit|reset)$/i.test(ae.type || '')) return true;
    }
    if (Date.now() - lastInteract < 20000) return true;
    return !!(window.getSelection && String(window.getSelection()));
  }
  function staleChip(on) {
    if (!nodes.stale) {
      if (!on) return;
      nodes.stale = h('button.stale', { type: 'button', onclick: function () { staleChip(false); render(true); } }, '有新数据 · 点击更新');
      document.body.appendChild(nodes.stale);
    }
    nodes.stale.classList.toggle('on', !!on);
    syncTopBtn();
  }
  // 跨过零点: 今天变了。看的是"今天"(没指定日期)的页面要跟着换到新的一天, 不然顶栏是今天、下面还是昨天, 自动刷新也对不上停了
  var dayPending = false;
  function checkToday() {
    var now = Date.now();
    // 平时一分钟问一次 /api/meta; 按看板时区算已经过了零点就早点问(最多 15 秒一次)
    var rolled = PB.dayOf(now / 1000) !== PB.meta.today;
    if (now - metaAt < (rolled ? 15000 : 60000)) return;
    metaAt = now;
    PB.api('/api/meta').then(function (m) {
      if (!m || !m.today || m.today === PB.meta.today) return;
      PB.meta.today = m.today;
      drawHeader();
      if (!span.end && route.view !== 'round' && route.view !== 'help') { dayPending = true; rollDay(); }
    }).catch(function () { /* 下次再问 */ });
  }
  function rollDay() {
    if (!dayPending || loading) return;
    if (userBusy()) { staleChip(true); return; }
    render(true, null, true);
  }
  function poll() {
    // 上一次还没回来、标签页在后台: 不问(切回来时会马上问一次)
    if ((polling && Date.now() - polling < 30000) || document.hidden || !PB.meta) return;
    checkToday();
    rollDay();
    var c = ctx(), k = cacheKey(c);
    polling = Date.now();
    // 轮次复盘只看最后一天
    PB.api('/api/status?' + PB.qs({ market: c.market, end: c.end, days: route.view === 'rounds' ? 1 : c.days }), { wait: 25 }).then(function (s) {
      polling = 0;
      linkFails = 0;
      showNotices({ link: null });
      setHalted(isHalted(s));
      // 请求期间换页了: 这是上一页的状态, 不用
      if (k !== cacheKey(ctx())) return;
      showNotices({ server: (s.engine.notices || []).concat(marketTrouble(s, c)) });
      lastSync = syncState(s, c);
      applySyncNode();
      // 刚才没打开的页: 连上了, 自动再打开
      if (failed && failed.key === k && !loading && Date.now() - failed.at > 5000) { render(); return; }
      if (loading || !current || current.key !== k) return;
      // 上次没刷新成功的、取来了没换上的: 数据变没变都再取一次, 成功了提示才收起来
      var again = current.held || (current.retry && Date.now() - current.at > 10000);
      // 正在进行、等结算的单轮页: 从进度里看不出它变没变, 隔一会儿取一次(正在操作就先不取; 一直停在搜索框里的, 过一阵说一声)
      if (current.every && !again) {
        var late = Date.now() - PB.dataAt - Math.max(current.every * 1000, current.took * 4);
        if (late > 0 && !userBusy()) render(true, null, true);
        else if (late > 25000) staleChip(true);
        return;
      }
      var now = current.stamp && AUTO.indexOf(route.view) >= 0 ? stampNow(s) : null;
      if (!again) {
        if (!now) return;
        if (now === current.stamp.v) { freshProgress(s.progress); return; }
      }
      if (userBusy()) { staleChip(true); return; }
      // 别在用户刚打开时刷; 大页面不要刷太勤
      if (again || Date.now() - current.at > Math.max(12000, current.took * 4)) render(true, null, true);
    }, function (e) {
      polling = 0;
      // 连不上、服务器自己出错、问得不对(比如市场的名字改了)是三回事
      lastSync = { text: !e.status ? '连不上看板服务' : PB.badAsk(e) ? '没取到同步进度' : '看板服务出错', cls: 'sync bad', title: e.message };
      applySyncNode();
      // 偶尔一次不算; 连着两次才提示(手机上看不到上面那个状态)
      if (++linkFails < 2 || PB.badAsk(e)) return;
      if (linkFails === 2) linkSince = Date.now();
      showNotices({ link: { key: 'link', level: 'bad', text: '从 ' + fmt.time(linkSince / 1000, false, true) + (e.status ? ' 起看板服务一直出错(' : ' 起连不上看板服务(') + e.message + ')'
        + (PB.dataAt ? ', 页面上的数停在 ' + fmt.time(PB.dataAt / 1000, false, true) : '') + '。连上以后会自动更新。' } });
    });
  }
  var linkFails = 0, linkSince = 0;
  // 看的是一个市场的页面(全部市场、说明页不算)
  function oneMarket() {
    return route.view !== 'all' && route.view !== 'help' && !(route.view === 'watch' && PB.watchScope && PB.watchScope(route.params) === 'all');
  }
  // 当前市场的轮次一直列不出来(别的市场正常): 单独说一声; 整个接口都不通时后台已经给了提示, 不重复
  function marketTrouble(s, c) {
    var t = s.trouble;
    if (!t || !oneMarket() || (s.engine.notices || []).some(function (n) { return n.key === 'list-down'; })) return [];
    return [{ key: 'trouble', level: 'bad', text: '从 ' + fmt.time(t.since, true) + ' 起列不出 ' + PB.ui.marketLabel(c.market) + ' 的轮次, 新收盘的先进不来; 后台会一直重试。最近一次出错: ' + t.err }];
  }
  // 顶栏右边那句: 当前页的数据同步到哪一步了
  function syncState(s, c) {
    if (PB.meta.offline) return { text: '只看缓存 (离线)', cls: 'sync', title: '当前以 --offline 模式运行，仅展示本地缓存数据' };
    var e = s.engine, p = s.progress, tasks = e.tasks || [];
    var mine = tasks.filter(function (t) { return (!oneMarket() || t.markets.indexOf(c.market) >= 0) && t.d1 <= c.d2 && t.d2 >= c.d1; })[0];
    var other = tasks.length ? tasks[0].text : '';
    var stalled = isHalted(s);
    var unlisted = (p.days || []).some(function (d) { return !d.listed; });
    var waiting = p.fetched < p.resolved ? '等待同步' : (unlisted ? '等待列出轮次' : '');
    var text = mine ? '同步中 · ' + mine.text
      : stalled ? '停更了, 原因见下面红字的提示'
        : waiting ? waiting + (other ? ' · 正在' + other : '')
          : other ? '后台在补别的数据, 不影响当前页 · ' + other : '已是最新';
    return {
      text: text,
      cls: 'sync' + (mine ? ' busy' : '') + (stalled || (e.last_error && Date.now() / 1000 - e.last_error_at < 120) ? ' bad' : ''),
      title: e.last_error ? '最近一次出错(' + fmt.time(e.last_error_at, true) + '): ' + e.last_error : text
    };
  }

  function onKey(e) {
    if (document.querySelector('.modal-bg')) return;
    if (e.target.closest('input,select,textarea') || e.metaKey || e.ctrlKey || e.altKey) return;
    var n = +e.key;
    if (n >= 1 && n <= NAV.length) {
      var targetView = NAV[n - 1].view;
      PB.go(targetView, navTargetArg(targetView));
      return;
    }
    if (oneRound() && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      // 单轮页: 上一轮 / 下一轮; 单轮的对手方页日期不起作用, 不换
      if (route.view !== 'round') return;
      e.preventDefault();
      var targetSlug = PB.roundNav && (e.key === 'ArrowLeft' ? PB.roundNav.prev : PB.roundNav.next);
      if (targetSlug) PB.go('round', targetSlug, route.params.a ? { a: route.params.a } : {});
      return;
    }
    var end = endDay();
    if (e.key === 'ArrowLeft') PB.setSpan(PB.dates.add(end, -1), span.days);
    else if (e.key === 'ArrowRight' && end < PB.meta.today) PB.setSpan(PB.dates.add(end, 1), span.days);
    else if (e.key === '/') { var s = document.querySelector('input.search'); if (s) { e.preventDefault(); s.focus(); } }
  }

  function start() {
    applyTheme();
    nodes.top = document.getElementById('top');
    nodes.main = document.getElementById('main');
    nodes.notices = document.getElementById('notices');
    nodes.topBtn = h('button.topbtn', { type: 'button', title: '回到顶部', onclick: function () { window.scrollTo({ top: 0, behavior: 'smooth' }); } }, '↑ 顶部');
    document.body.appendChild(nodes.topBtn);
    window.addEventListener('scroll', syncTopBtn, { passive: true });
    // 用户手动滚屏时取消待恢复的返回定位, 避免和手势抢滚动
    ['wheel', 'touchmove'].forEach(function (ev) { window.addEventListener(ev, function () { pendingScroll = null; }, { passive: true }); });
    var resizeRaf = 0;
    window.addEventListener('resize', function () {
      if (resizeRaf) return;
      resizeRaf = requestAnimationFrame(function () { resizeRaf = 0; syncTopHeight(); PB.syncTableFits(); });
    });
    boot();
  }

  function boot() {
    PB.api('/api/meta', { wait: 25 }).then(function (meta) {
      PB.meta = meta;
      metaAt = Date.now();
      if (meta.offline) {
        lastSync = { text: '只看缓存 (离线)', cls: 'sync', title: '当前以 --offline 模式运行，仅展示本地缓存数据' };
      }
      PB.setZone(meta.tz);
      var parsed = parseHash();
      // 链接里带了页面但没带市场(旧版链接省掉了第一个市场): 就是第一个市场; 只有空地址才接着用上次的市场
      var hasRoute = /^#\/?[a-z]/.test(window.location.hash || '');
      var stored = PB.store.get('market', '');
      market = parsed.market || (hasRoute || !PB.hasMarket(stored) ? meta.markets[0].key : stored);
      if (parsed.badMarket) PB.toast('未找到市场 "' + parsed.badMarket + '"，已切换到 ' + (PB.ui && PB.ui.marketLabel ? PB.ui.marketLabel(market) : market), true);
      PB.store.set('market', market);
      route = { view: parsed.view, arg: parsed.arg, params: parsed.params };
      span = { end: parsed.end && parsed.end < meta.today ? parsed.end : null, days: parsed.days };
      writeHash(true);
      // 这时就开始听: 等名单取回来的那一会儿, 点书签、按返回也要换页
      window.addEventListener('hashchange', follow);
      drawHeader();
      return PB.reloadLists().then(listen);
    }, function (e) {
      // 看板服务还没起来 / 网络断了: 隔几秒自动再试, 不用手动刷新
      nodes.main.innerHTML = '';
      nodes.main.appendChild(h('div.card', PB.ui.error(e), h('p.muted', '5 秒后自动再试 ……')));
      if (!PB.badAsk(e)) setTimeout(boot, 5000);
    }).catch(function (e) {
      nodes.main.innerHTML = '';
      nodes.main.appendChild(PB.ui.error(e));
    });
  }

  // 地址变了(点了链接、前进后退、手改): 换到那一页
  function follow() {
    var p = parseHash();
    var prevHash = hashFor(route.view, route.arg, route.params);
    if (window.location.hash === prevHash) return;
    // 记下离开的那一页滚到哪了; 回到看过的页(浏览器返回)接着看, 新页从顶上开始
    scrollMemo[prevHash] = window.scrollY;
    route = { view: p.view, arg: p.arg, params: p.params };
    span = { end: p.end && p.end < PB.meta.today ? p.end : null, days: p.days };
    if (p.market) market = p.market; else market = PB.meta.markets[0].key;
    if (p.badMarket) {
      PB.toast('未找到市场 "' + p.badMarket + '"，已切换到 ' + (PB.ui && PB.ui.marketLabel ? PB.ui.marketLabel(market) : market), true);
      writeHash(true);
    }
    PB.store.set('market', market);
    var nextHash = hashFor(route.view, route.arg, route.params);
    var targetY = scrollMemo[nextHash] != null ? scrollMemo[nextHash] : (scrollMemo[window.location.hash] || 0);
    drawHeader();
    render(false, targetY);
  }

  // 画第一页, 开始听键盘, 定时问后台
  function listen() {
    render();
    document.addEventListener('keydown', onKey);
    ['pointerdown', 'keydown', 'input'].forEach(function (t) { nodes.main.addEventListener(t, function () { lastInteract = Date.now(); }, true); });
    setInterval(poll, 6000);
    // 标签页切回来: 马上问一次(在后台时不问)
    document.addEventListener('visibilitychange', function () { if (!document.hidden) poll(); });
    poll();
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
