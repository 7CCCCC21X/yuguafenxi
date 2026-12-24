// 应用外壳: 顶栏(市场、日期范围)、导航、路由、后台有新数据时自动刷新。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  PB.remarks = Object.create(null);
  PB.watched = Object.create(null);
  PB.names = Object.create(null);     // 观察列表里的人的昵称: 快切、入口这些没带名字的地方用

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
  // 返回时接着看: 每个地址栏位置的滚动高度; 最近取过的数据(返回时先画出来, 旧了再悄悄换新的)
  var scrollMemo = {};
  var dataCache = {}, cacheOrder = [];
  var lastInteract = 0, lastMove = 0;   // 上一次点、打字的时间; 上一次鼠标在页面里动的时间
  var linkHash = null, linkWho = false;   // 刚点的页内链接去哪(和前进后退分开: 点链接的从顶上开始看); 点的是不是一个人的名字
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
  // 每张表量一下: 放得下的表头吸顶; 放不下的(narrow)从右往左把次要的列一列列收起来, 收到放得下为止: 先收 hide-m 的, 再收 hide-s 的(x3 = 收起第 3 列);
  // 都收了还放不下就用手机的排法(tight), 再不行才横着滚。不按窗口宽度定死: 一样宽的窗口, 名字长、数字大的表先放不下, 右边的盈亏、按钮就被切掉了
  var tableMarks = /\b(fits|narrow|tight|x\d+)\b/g;
  PB.syncTableFits = function () {
    if (!nodes.main) return;
    function mark(w, c) { w.className += ' ' + c; }
    function over(w) { return w.scrollWidth > w.clientWidth + 1; }
    function shape(w) { return [window.innerWidth, w.clientWidth].concat([].map.call(w.querySelectorAll('thead th'), function (t) { return t.className; })).join(); }
    // 只是打字筛了一下、又显示了几百行: 列没变、宽度没变、也还放得下的, 就照原来的(上千行的表从头量一遍要几百毫秒)
    var wraps = [].filter.call(nodes.main.querySelectorAll('.tablewrap'), function (w) { return !w.fitFor || w.fitFor !== shape(w) || over(w); });
    var at = wraps.map(function (w) { return w.scrollLeft; });
    function columns(w) {
      var need = w.scrollWidth - w.clientWidth, ths = w.querySelectorAll('thead th'), out = [];
      ['hide-m', 'hide-s'].forEach(function (c) {
        for (var i = ths.length - 1; i >= 0 && need > 0; i--) {
          if (!ths[i].classList.contains(c) || !ths[i].offsetWidth) continue;
          need -= ths[i].offsetWidth;
          out.push('x' + (i + 1));
        }
      });
      return need > 0 ? 'tight' : out.join(' ');
    }
    wraps.forEach(function (w) { w.className = w.className.replace(tableMarks, '').trim(); });
    if (window.innerWidth > 640) {
      var seen = wraps.filter(function (w) { return w.clientWidth > 0; }), left = seen.filter(over);
      left.forEach(function (w) { mark(w, 'narrow'); });
      for (var i = 0; i < 2 && (left = left.filter(over)).length; i++) {
        left.map(columns).forEach(function (c, j) { mark(left[j], c); });
      }
      left = left.filter(over);
      left.forEach(function (w) { mark(w, 'tight'); });
      left = left.filter(over);
      seen.forEach(function (w) { if (left.indexOf(w) < 0) mark(w, 'fits'); });
    }
    wraps.forEach(function (w, i) {
      if (at[i] && w.scrollLeft !== at[i]) w.scrollLeft = at[i];
      w.fitFor = w.clientWidth ? shape(w) : '';
    });
  };
  // 一页好几张表, 每张画完都会来叫: 一帧里只量一次
  var fitsRaf = 0;
  PB.fitTables = function () {
    if (!fitsRaf) fitsRaf = requestAnimationFrame(function () { fitsRaf = 0; PB.syncTableFits(); });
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
      if (replace) history.replaceState(history.state, '', hash); else window.location.hash = hash;
    } catch (e) { /* 限频 */ }
  }
  // 要离开现在这一页: 滚到哪、筛的是什么都记下来, 回来时接着看
  function leave() {
    var here = hashFor(route.view, route.arg, route.params), v = PB.views[route.view];
    scrollMemo[here] = window.scrollY;
    if (v && v.keepsParams) lastParams[route.view] = route.params;
    pendingScroll = anchor = linkHash = null;
    spanAt = 0;
    return here;
  }
  // 新开的这一页是从哪一页来的, 记在它这条历史里: "返回地址"、"收起"用浏览器的返回, 回到原来那一行、原来的筛选
  function stampFrom(hash) { try { history.replaceState({ from: hash }, ''); } catch (e) { /* 限频 */ } }
  PB.backTo = function (test) {
    var from = history.state && history.state.from;
    if (!from || !test(from)) return false;
    linkHash = null;   // 点的虽然是个链接, 走的是返回: 不从顶上看, 回到原来的位置
    history.back();
    return true;
  };

  // 在「地址」和「对手方」之间切顶部导航时自动带入当前地址
  function navTargetArg(view) {
    if (route.arg && (route.view === 'address' || route.view === 'versus') && (view === 'address' || view === 'versus')) {
      return route.arg;
    }
    return '';
  }

  // 换了一天、点了顶上的快捷跳转: 盯住那张卡片, 上面晚到的内容把它挤下去了再对一次(自己滚动了就不管了)
  var anchor = null;   // {t: 卡片标题 | id: 卡片的 id, y: 它离窗口顶上多远}
  function headOf(card) { return card.textContent.replace(/\s*\(.*$/, ''); }
  function keepCard() {
    if (['address', 'versus', 'rounds'].indexOf(route.view) < 0 || window.scrollY < 200) return null;
    var low = nodes.top.getBoundingClientRect().bottom, found = null;
    [].some.call(nodes.main.querySelectorAll('.card h3'), function (t) {
      var y = t.getBoundingClientRect().top;
      if (y > low && y < window.innerHeight) found = { t: headOf(t), y: y };
      return y > low;
    });
    return found;
  }
  // 盯着的卡片现在离该在的地方差多少(页面上还没有它: 0)
  function anchorOff(a) {
    var el = a.id ? document.getElementById(a.id) : [].filter.call(nodes.main.querySelectorAll('.card h3'), function (t) { return headOf(t) === a.t; })[0];
    return el ? el.getBoundingClientRect().top - a.y : 0;
  }
  function alignCard() {
    if (!anchor) return;
    var a = anchor;
    requestAnimationFrame(function () {
      if (anchor !== a) return;
      var off = anchorOff(a);
      if (Math.abs(off) > 2) window.scrollBy(0, off);
    });
  }
  // 你自己滚屏了: 不再盯着那张卡片, 也不再往记住的位置去
  function letGo() { anchor = pendingScroll = null; }
  // 顶上的快捷跳转: 滚过去, 停在那张卡片上
  PB.jumpTo = function (id) {
    var node = document.getElementById(id);
    if (!node) return;
    anchor = null;
    node.scrollIntoView({ behavior: 'smooth', block: 'start' });
    // 滚到了才盯住(滚的过程中位置一直在变)
    var last = null, n = 0, t = setInterval(function () {
      var y = node.getBoundingClientRect().top;
      if (!node.isConnected || ++n > 30) { clearInterval(t); return; }
      if (last !== null && Math.abs(y - last) < 1) { clearInterval(t); anchor = { id: id, y: y }; }
      last = y;
    }, 120);
    if (PB.onCleanup) PB.onCleanup(function () { clearInterval(t); });
  };
  var pendingScroll = null;
  // 晚到的内容(按价位、买入时间这些)画好了: 位置再对一次
  PB.restoreScroll = function () {
    alignCard();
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
    var from = leave();
    route = { view: view, arg: arg || '', params: asText(params || (PB.views[view] && PB.views[view].keepsParams ? lastParams[view] : null)) };
    writeHash(false);
    if (hashFor(route.view, route.arg, route.params) !== from) stampFrom(from);
    render();
    window.scrollTo(0, 0);
  };
  // 打开一个人的链接(点了表里的一行), 和点他的名字一样
  PB.open = function (hash) {
    if (hash === window.location.hash) return;
    linkHash = hash;
    linkWho = true;
    window.location.hash = hash;
  };
  // 页面自己的参数(筛选之类): 只改地址栏, 不重画; redraw=true 时重画(keepCache 时优先复用缓存、保持滚动)
  PB.setParams = function (patch, redraw, keepCache) {
    Object.assign(route.params, asText(patch));
    writeHash(true);
    if (redraw) render(!keepCache, keepCache === 'top' ? 0 : (keepCache ? window.scrollY : null));
  };
  // 页面画的时候把地址栏改成规范的样子(地址转小写、名字换成地址): 表格记忆的 key 跟着改
  PB.replaceArg = function (arg) { route.arg = arg; writeHash(true); PB.ctxKey = ctxKeyOf(ctx()); drawHeaderNav(); };
  var spanAt = 0, spanFrom = '';
  PB.setSpan = function (end, days) {
    if (end && end < PB.dates.first) end = PB.dates.first;
    end = end && end !== PB.meta.today ? end : null;
    days = days || 1;
    // 按住 ←/→ 连着换的只留一条历史, 不然要按很多次返回才出得去; 看着哪张卡片, 换了一天还看它(这一天的还没取回来就又换了: 还是刚才那张)
    var again = Date.now() - spanAt < 1500, card = keepCard() || (again || loading ? anchor : null);
    var to = hashFor(route.view, route.arg, route.params, { end: end, days: days });
    // 连着换, 又换回了出发的那一天: 就是返回。不然历史里有两条一样的, 下一次按返回像没反应
    if (again && to === spanFrom) { history.back(); return; }
    var from = leave();
    anchor = card;
    span.end = end;
    span.days = days;
    writeHash(again);
    if (!again) spanFrom = from;
    spanAt = to === from ? 0 : Date.now();   // 点的就是现在这一天: 没多一条历史, 后面的不算"连着换"
    drawHeader();
    render();
    if (!anchor) window.scrollTo(0, 0);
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
  function dropListPages() {
    Object.keys(dataCache).forEach(function (k) { if (LISTS_IN.indexOf(dataCache[k].view) >= 0) delete dataCache[k]; });
    cacheOrder = cacheOrder.filter(function (k) { return dataCache[k]; });
  }
  var listsBad = false, listsSeq = 0;
  function listsText() { return JSON.stringify([PB.remarks, PB.watched, PB.names]); }
  // 取名单, 和手上的不一样返回 true; 没取到的记下来, 连上以后再取(不影响看数据)
  function fetchLists() {
    var my = ++listsSeq, was = listsText();
    return Promise.all([PB.api('/api/remarks'), PB.api('/api/watch?brief=1')]).then(function (x) {
      if (my !== listsSeq) return false;
      PB.remarks = Object.assign(Object.create(null), x[0] || {});
      PB.watched = Object.create(null);
      (x[1].wallets || []).forEach(function (w) { PB.watched[w] = true; });
      PB.names = Object.assign(Object.create(null), x[1].names || {});
      listsBad = false;
      return listsText() !== was;
    }).catch(function () { listsBad = true; return false; });
  }
  // 后面接着 PB.refresh 的很多: 不能把"变没变"传给它, 那样会当成自动刷新, 你刚点过就先不换
  PB.reloadLists = function () { dropListPages(); return fetchLists().then(function () { /* 不往下传 */ }); };
  // 名单变了(在手机上加了观察、刚才没取到): 这一页的数据在手上就直接重画, 不用重新下载
  function redrawLists() {
    dropListPages();
    if (loading) return;   // 这一页的数据正在路上: 到了就按新名单画, 不要重新取一遍
    // 刚打开、还没动过的直接换; 动过了就看忙不忙(见 userBusy)
    if (dataCache[cacheKey(ctx())]) render(false, window.scrollY, lastInteract > 0); else render(true, null, lastInteract > 0);
  }
  function checkLists() { return fetchLists().then(function (changed) { if (changed) redrawLists(); }); }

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
  function noDates() { return oneRound() || route.view === 'help'; }

  // 颜色: 跟随系统 → 和系统相反的那种 → 另一种 → 跟随系统
  var THEMES = { auto: '跟随系统', light: '浅色', dark: '深色' };
  function nextTheme() {
    var dark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    var order = dark ? ['auto', 'light', 'dark'] : ['auto', 'dark', 'light'];
    return order[(order.indexOf(theme) + 1) % 3];
  }

  // 换市场。不分市场的页面(全部市场、说明)去它的排行榜; 单轮页去那一天的轮次; 单轮的对手方: 那一轮不是新市场的, 改看所选日期的;
  // 选中的那一段连涨 / 连跌也是原来那个市场的; 观察列表看着全部市场合计的, 改成只看这个市场
  function pickMarket(m) {
    if (!m) {
      if (route.view !== 'watch') { PB.go('all'); return; }
      PB.store.set('watchScope', 'all');
      PB.setParams({ m: 'all' }, true, true);
      return;
    }
    leave();
    market = m;
    PB.store.set('market', market);
    if (route.view === 'watch') PB.store.set('watchScope', 'cur');
    if (route.view === 'all' || route.view === 'help') route = { view: 'board', arg: '', params: asText(lastParams.board) };
    else if (route.view === 'round') route = { view: 'rounds', arg: '', params: {} };
    else route = { view: route.view, arg: route.arg, params: Object.assign({}, route.params, { r: '', run: '' }, route.view === 'watch' ? { m: 'cur' } : null) };
    writeHash(false);
    drawHeader();
    render();
    window.scrollTo(0, 0);
  }
  // 市场有 110 个: 最近看过的几个放在下拉框最上面(现在这个排第一)
  function drawRecentMarkets() {
    var old = PB.store.get('recentMarkets', []), list = (Array.isArray(old) ? old : []).filter(PB.hasMarket);
    if (oneMarket()) list = [market].concat(list.filter(function (k) { return k !== market; })).slice(0, 6);
    if (JSON.stringify(list) !== JSON.stringify(old)) PB.store.set('recentMarkets', list);
    var key = list.join();
    if (nodes.recent && nodes.recent.key === key) return;
    if (nodes.recent && nodes.recent.parentNode) nodes.marketSel.removeChild(nodes.recent);
    nodes.recent = h('optgroup', { label: '最近看过' }, list.map(function (k) { return h('option', { value: k }, PB.ui.marketLabel(k)); }));
    nodes.recent.key = key;
    if (list.length > 1) nodes.marketSel.insertBefore(nodes.recent, nodes.marketSel.children[1]);
  }

  // 同一个市场在"最近看过"和它自己那一组里各有一项。鼠标、手指点开的: 停在最上面, 好挑最近看过的;
  // 键盘 ↑/↓: 从它自己那一组往下走(最近看过的会重新排, 从那里走就只在两个市场之间来回)
  function pickSame(recent) {
    var sel = nodes.marketSel, v = sel.value;
    [].some.call(sel.options, function (o) {
      if (o.value !== v || (o.parentNode === nodes.recent) !== recent) return false;
      o.selected = true;
      return true;
    });
  }

  // 只建一次, 之后 drawHeader 就地改: 换日期、换市场时, 正在用的按钮、日期框不会失去焦点
  function buildHeader() {
    var groups = {};
    PB.meta.markets.forEach(function (m) { (groups[m.group] = groups[m.group] || []).push(m); });
    var sel = nodes.marketSel = h('select.market', {
      'aria-label': '市场', title: '切换市场',
      // 选完市场焦点还在框上: ←/→ 照样换日期, 不要换掉市场(↑/↓ 才换市场)
      onpointerdown: function () { pickSame(true); },
      onkeydown: function (e) {
        if (/^(Arrow(Up|Down)|Page(Up|Down))$/.test(e.key)) pickSame(false);
        if ((e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') || e.altKey || e.ctrlKey || e.metaKey || noDates()) return;
        e.preventDefault();
        stepDay(e.key === 'ArrowLeft' ? -1 : 1);
      },
      onchange: function () { pickMarket(sel.value); }
    }, h('option', { value: '' }, '全部市场'), Object.keys(groups).map(function (g) {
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
    nodes.prev = h('button.icon', { type: 'button', title: '前一天 (←)', 'aria-label': '前一天', onclick: function () { stepDay(-1); } }, '‹');
    nodes.next = h('button.icon', { type: 'button', title: '后一天 (→)', 'aria-label': '后一天', onclick: function () { stepDay(1); } }, '›');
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
    nodes.brand = h('a.brand', { onclick: function (e) { if (newTab(e)) return; e.preventDefault(); PB.go('board'); } }, h('b', 'Poly'), ' 盈亏看板');   // 点 Logo 回排行榜, 留在当前市场
    nodes.top.innerHTML = '';
    nodes.top.appendChild(h('div.topbar',
      nodes.brand, sel, nodes.datebox, nodes.spans,
      h('span.grow'),
      nodes.sync,
      themeBtn,
      PB.meta.auth ? h('form.logout', { method: 'post', action: '/logout' }, h('button.small', { type: 'submit' }, '退出')) : null));
    nodes.top.appendChild(h('nav.nav', NAV.map(function (n, i) {
      return h('a', { title: '快捷键 ' + (i + 1), onclick: function (e) { if (newTab(e)) return; e.preventDefault(); PB.go(n.view, navTargetArg(n.view)); } }, n.label);
    })));
  }
  // 按着 Ctrl / ⌘ / Shift 点的: 浏览器自己开新标签、新窗口
  function newTab(e) { return e.ctrlKey || e.metaKey || e.shiftKey; }
  function stepDay(n) { if (n < 0 ? endDay() > PB.dates.first : endDay() < PB.meta.today) PB.setSpan(PB.dates.add(endDay(), n), span.days); }
  function drawHeader() {
    if (!nodes.marketSel) buildHeader();
    var end = endDay();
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
  // 后台停更了没有、磁盘剩得不多先不补以前的日子没有(low: 全部市场的不补; tight: 都不补): 页面上"正在拉成交、会自己更新"这类话跟着换(见 views.js 的 ui.whenLive)
  PB.back = { halted: false, low: false, tight: false };
  function setBack(s) {
    var ns = s.engine.notices || [], has = function (k) { return ns.some(function (n) { return n.key === k; }); };
    var now = { halted: ns.some(function (n) { return n.level === 'bad'; }), low: has('disk-low') || has('disk-tight'), tight: has('disk-tight') };
    if (JSON.stringify(now) === JSON.stringify(PB.back)) return;
    PB.back = now;
    nodes.main.querySelectorAll('.livetext').forEach(function (el) { el.textContent = el.say(); });
  }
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
  // 等得久: 灰块下面说一声还在取, 15 秒还没好给个"再试一次"
  var waitTimer = 0;
  function sayWaiting(my, box) {
    var line = h('p.muted'), t0 = Date.now();
    clearInterval(waitTimer);
    waitTimer = setInterval(function () {
      if (my !== token || !loading || !box.isConnected) { clearInterval(waitTimer); return; }
      var s = Math.round((Date.now() - t0) / 1000);
      if (s < 4) return;
      line.textContent = '还在取数据, 已经等了 ' + s + ' 秒 …… ';
      if (s >= 15) line.appendChild(h('button.small', { type: 'button', onclick: function () { render(); } }, '再试一次'));
      if (!line.parentNode) box.insertBefore(line, box.firstChild);
    }, 1000);
  }
  // 重画以后键盘还停在原来那个按钮、原来那个人的那一行上(名次变了行会挪: 认人、认字, 不认第几个)
  var FOCUS = 'a[href],button,select,input,[tabindex="0"]';
  function faceOf(el) {
    var w = el.querySelector && el.querySelector('[data-w]'), row = el.tagName !== 'TR' && el.closest('tr'), of = row && row.querySelector('[data-w]');
    return el.tagName + '|' + (w ? w.getAttribute('data-w') : (of ? of.getAttribute('data-w') + '|' : '') + (el.getAttribute('aria-label') || el.textContent).slice(0, 40));
  }
  function focusMark() {
    var ae = document.activeElement;
    if (!ae || !nodes.main.contains(ae) || ae === nodes.main) return null;
    return { i: [].indexOf.call(nodes.main.querySelectorAll(FOCUS), ae), face: faceOf(ae) };
  }
  function focusBack(f) {
    var list = nodes.main.querySelectorAll(FOCUS), best = -1;
    for (var i = 0; i < list.length; i++) if (faceOf(list[i]) === f.face && (best < 0 || Math.abs(i - f.i) < Math.abs(best - f.i))) best = i;
    if (best >= 0) try { list[best].focus({ preventScroll: true }); } catch (e) { /* ignore */ }
  }
  // quiet: 后台刷新(不清空页面、保持滚动位置); scrollTo: 画完滚到哪(返回时用);
  // auto: 不是你点的(true: 页面自己刷新; 一个时刻: 那时刚打开这一页, 在换新数据), 你正忙着就先不换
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
    // 看过的页先画出来(返回不用等, 断网时也看得到); 取来超过一分钟的, 画完再悄悄换新的。
    // 同一页只是换个看法(切标签、改筛选): 数据就在手上, 不重新取, 变没变由 poll 管
    var same = !!(current && current.key === key);
    var hit = !quiet && dataCache[key] || null;
    if (!quiet && !hit) {
      PB.charts.hideTip();
      runCleanups();
      main.innerHTML = '';
      var skel = h('div.skel',
        h('div.skel-bar.w40'),
        h('div.skel-grid', h('div.skel-card'), h('div.skel-card'), h('div.skel-card'), h('div.skel-card')),
        h('div.skel-box'));
      main.appendChild(skel);
      sayWaiting(my, skel);
    }
    var started = Date.now();
    loading = !hit;
    Promise.resolve(hit ? hit.data : v.load(c)).then(function (data) {
      if (my !== token) return;
      loading = false;
      // 自动刷新的数据到了, 可这会儿你刚开始打字、选文字: 先不换, 亮"有新数据", 忙完了再换(见 poll)
      if (auto && userBusy(auto)) {
        if (current) current.held = true;
        dayPending = dayPending || rolled;
        staleChip(true);
        return;
      }
      var at = hit ? hit.at : (data && data.at) || Date.now(), old = !quiet && !same && Date.now() - at > 60000;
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
      // 盯着的卡片不在原来的位置了: 你自己滚走了(拖滚动条、页面里查找 ……), 不要再拉回去
      if (anchor && Math.abs(anchorOff(anchor)) > 40) anchor = null;
      var y = window.scrollY;
      // 横着滚过的表: 刷新以后还停在那里
      var xs = [].map.call(main.querySelectorAll('.tablewrap'), function (w) { return w.scrollLeft; }), focus = same ? focusMark() : null;
      // 旧页面里的图被换掉时收不到 mouseleave, 悬浮的数值框会一直挂着
      PB.charts.hideTip();
      oldCleanups.forEach(function (fn) { try { fn(); } catch (e) { /* ignore */ } });
      main.innerHTML = '';
      main.appendChild(box);
      if (same && xs.some(Boolean)) [].forEach.call(box.querySelectorAll('.tablewrap'), function (w, i) { if (xs[i]) w.scrollLeft = xs[i]; });
      requestAnimationFrame(syncTopHeight);
      PB.fitTables();
      if (focus) focusBack(focus);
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
      current = { key: newKey, at: at, took: hit ? (current ? current.took : 500) : Date.now() - started, stamp: stampOf(data), every: v.every ? v.every(data) : 0 };
      document.title = pageTitle(v, c, data);
      failed = null;
      showNotices({ page: null });
      staleChip(false);
      alignCard();
      // 拿出来的是以前的: 马上问一次后台变没变, 变了才重新取; 问不出来的(结算了的单轮)直接取。不等你停手, 旧数摆着会看错
      if (old) { if (current.every || (current.stamp && AUTO.indexOf(route.view) >= 0)) poll(Date.now()); else render(true, null, Date.now()); }
    }).catch(function (e) {
      if (my !== token) return;
      loading = false;
      if (PB.aborted(e)) return;
      var why = (e && e.message) || String(e);
      // 后台刷新没成功: 原来的内容留着, 说清楚是几点的数据, 过一会儿自动再试
      if (quiet && current && current.key === key) {
        current.at = Date.now();
        current.retry = true;
        staleChip(!!nodes.stale && nodes.stale.classList.contains('on'));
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
  var notices = { link: null, page: null, server: [], build: null };
  function showNotices(patch) {
    Object.assign(notices, patch);
    // 连不上看板时, 没刷新成功是一回事, 不用说两遍
    drawNotices([notices.link || notices.page].concat(notices.server, notices.build).filter(Boolean));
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
        n.reload ? h('button.small.primary', { type: 'button', onclick: function () { window.location.reload(); } }, '刷新页面') : null,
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
    drawRecentMarkets();
    // 不是只看一个市场的页面(全部市场、观察列表的合计): 框里写"全部市场"
    var shown = oneMarket() || route.view === 'help' ? market : '';
    if (nodes.marketSel.value !== shown) nodes.marketSel.value = shown;
    nodes.datebox.hidden = nodes.spans.hidden = noDates();
    nodes.brand.setAttribute('href', hashFor('board', '', {}));
    var links = nodes.top.querySelectorAll('nav.nav a');
    NAV.forEach(function (n, i) {
      if (!links[i]) return;
      var on = route.view === n.view || (route.view === 'round' && n.view === 'rounds');
      links[i].classList.toggle('on', on);
      if (on) links[i].setAttribute('aria-current', 'page'); else links[i].removeAttribute('aria-current');
      links[i].setAttribute('href', hashFor(n.view, navTargetArg(n.view), {}));
    });
    scrollActiveNav();
  }

  // ---------- 后台状态 / 自动刷新 ----------
  // 用户正在操作(文本输入、刚点过、选中了文字、开了弹窗)时不重画, 先亮"有新数据"按钮; 下拉/勾选框失焦后不永久锁死自动刷新
  // since(一个时刻): 那时刚打开这一页, 或者刚切回这个标签页。那以后又点过、打过字才算忙, 鼠标在动不算
  PB.busy = function () { return userBusy(); };
  function userBusy(since) {
    var fresh = typeof since === 'number';
    // 鼠标在名字旁边的小条上也算: 这时换掉表格, 小条没了, 点下去就点到底下那一行
    if (document.querySelector('.modal-bg, .whobar:hover')) return true;
    var ae = document.activeElement;
    // 顶栏不跟着页面重画, 光标停在日期框里不碍事
    if (ae && nodes.main.contains(ae)) {
      if (ae.tagName === 'TEXTAREA') return true;
      if (ae.tagName === 'INPUT' && !/^(checkbox|radio|button|submit|reset)$/i.test(ae.type || '')) return true;
    }
    if (fresh ? lastInteract > since : Date.now() - lastInteract < 20000) return true;
    // 鼠标正在页面里动、正看着图上的数: 这时换掉表格, 点下去就换了个人, 数值框也没了。停在图上一分钟没动的不算: 开着放一边的看板要接着更新
    var still = Date.now() - Math.max(lastMove, lastInteract);
    if (!fresh && (still < 3000 || (still < 60000 && PB.charts.tipShown()))) return true;
    return !!(window.getSelection && String(window.getSelection()));
  }
  function staleChip(on) {
    if (!nodes.stale) {
      if (!on) return;
      nodes.stale = h('button.stale', { type: 'button', onclick: function () { nodes.stale.textContent = '正在更新 ……'; render(true); } });
      document.body.appendChild(nodes.stale);
    }
    nodes.stale.textContent = '有新数据 · 点击更新';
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
      if (!m || !m.today) return;
      // 看板更新过了: 开着的还是旧页面
      showNotices({ build: m.build !== PB.meta.build ? { key: 'build-' + m.build, level: 'warn', reload: true, text: '看板已经更新, 现在开着的还是旧页面。' } : null });
      // 名单在别的设备上改过了, 或者刚才没取到
      if (m.lists !== PB.meta.lists || listsBad) { PB.meta.lists = m.lists; checkLists(); }
      if (m.today === PB.meta.today) return;
      PB.meta.today = m.today;
      PB.meta.first_day = m.first_day;
      drawHeader();
      if (!span.end && route.view !== 'round' && route.view !== 'help') { dayPending = true; rollDay(); }
    }).catch(function () { /* 下次再问 */ });
  }
  function rollDay() {
    if (!dayPending || loading) return;
    if (userBusy()) { staleChip(true); return; }
    render(true, null, true);
  }
  // since: 刚打开的(返回、切回来的)一页, 问变没变; 变了马上换, 见 userBusy
  function poll(since) {
    var fresh = typeof since === 'number';
    // 上一次还没回来、标签页在后台: 不问(切回来时会马上问一次)
    if ((!fresh && polling && Date.now() - polling < 30000) || document.hidden || !PB.meta) return;
    checkToday();
    rollDay();
    var c = ctx(), k = cacheKey(c);
    polling = Date.now();
    // 轮次复盘只看最后一天
    PB.api('/api/status?' + PB.qs({ market: c.market, end: c.end, days: route.view === 'rounds' ? 1 : c.days }), { wait: 25 }).then(function (s) {
      polling = 0;
      linkFails = 0;
      showNotices({ link: null });
      setBack(s);
      // 请求期间换页了: 这是上一页的状态, 不用
      if (k !== cacheKey(ctx())) return;
      showNotices({ server: (s.engine.notices || []).concat(marketTrouble(s, c)) });
      lastSync = syncState(s, c);
      applySyncNode();
      // 刚才没打开的页: 连上了, 自动再打开
      if (failed && failed.key === k && !loading && Date.now() - failed.at > 5000) { render(true); return; }
      if (loading || !current || current.key !== k) return;
      // 上次没刷新成功的、取来了没换上的: 数据变没变都再取一次, 成功了提示才收起来
      var again = current.held || (current.retry && Date.now() - current.at > 10000);
      // 正在进行、等结算的单轮页: 从进度里看不出它变没变, 隔一会儿取一次(正在操作就先不取; 一直停在搜索框里的, 过一阵说一声)
      if (current.every && !again) {
        var late = Date.now() - PB.dataAt - Math.max(current.every * 1000, current.took * 4);
        if (late > 0 && !userBusy(since)) render(true, null, fresh ? since : true);
        else if (late > 25000) staleChip(true);
        return;
      }
      var now = current.stamp && AUTO.indexOf(route.view) >= 0 ? stampNow(s) : null;
      if (!again) {
        if (!now) return;
        if (now === current.stamp.v) { freshProgress(s.progress); return; }
      }
      if (userBusy(since)) { staleChip(true); return; }
      // 别在用户刚打开时刷; 大页面不要刷太勤
      if (fresh || again || Date.now() - current.at > Math.max(12000, current.took * 4)) render(true, null, fresh ? since : true);
    }, function (e) {
      polling = 0;
      // 连不上、服务器自己出错、问得不对(比如市场的名字改了)是三回事
      lastSync = { text: !e.status ? '连不上看板服务' : PB.badAsk(e) ? '没取到同步进度' : '看板服务出错', cls: 'sync bad', title: e.message };
      applySyncNode();
      // 偶尔一次不算; 连着两次才提示(手机上看不到上面那个状态)
      if (++linkFails < 2 || PB.badAsk(e)) return;
      if (linkFails === 2) linkSince = Date.now();
      showNotices({ link: { key: 'link', level: 'bad', text: '从 ' + fmt.time(linkSince / 1000, false, true) + (e.status ? ' 起看板服务一直出错(' + e.message + ')' : ' 起连不上看板服务')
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
    var stalled = PB.back.halted;
    var unlisted = (p.days || []).some(function (d) { return !d.listed; });
    // 全部市场合计的页面: 进度是单个市场的, 说的不是这一页(还差多少正文里有)
    var one = oneMarket(), waiting = !one ? '' : p.fetched < p.resolved ? '等待同步' : (unlisted ? '等待列出轮次' : '');
    var text = mine ? '同步中 · ' + mine.text
      : stalled ? '停更了, 原因见下面红字的提示'
        : waiting ? waiting + (other ? ' · 正在' + other : '')
          : other ? '后台在补别的数据, 不影响当前页 · ' + other : one ? '已是最新' : '';
    return {
      text: text,
      // 红的只表示现在不通: 补数据时被限流一两次很平常, 已经恢复的不标红(鼠标移上去还能看到最近一次为什么)
      cls: 'sync' + (mine ? ' busy' : '') + (stalled || e.failing ? ' bad' : ''),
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
    if (noDates() && /^Arrow/.test(e.key)) return;
    if (e.key === 'ArrowLeft') stepDay(-1);
    else if (e.key === 'ArrowRight') stepDay(1);
    else if (e.key === '/') { var s = document.querySelector('input.search'); if (s) { e.preventDefault(); s.focus(); } }
  }

  function start() {
    applyTheme();
    nodes.top = document.getElementById('top');
    nodes.main = document.getElementById('main');
    nodes.notices = document.getElementById('notices');
    // 有一个脚本没下载下来(网断了一下): 说清楚, 不要一直"加载中"
    if (!PB.charts || !PB.views || !PB.views.board || !PB.views.versus) {
      nodes.main.innerHTML = '';
      nodes.main.appendChild(h('div.card', h('p.error', '页面没下载全, 刷新一下就好。'), h('button.primary', { type: 'button', onclick: function () { window.location.reload(); } }, '刷新页面')));
      return;
    }
    nodes.topBtn = h('button.topbtn', { type: 'button', title: '回到顶部', onclick: function () { letGo(); window.scrollTo({ top: 0, behavior: 'smooth' }); } }, '↑ 顶部');
    document.body.appendChild(nodes.topBtn);
    window.addEventListener('scroll', syncTopBtn, { passive: true });
    // 用户手动滚屏时取消待恢复的返回定位, 避免和手势抢滚动(按在滚动条上的目标是 html; 中键是自动滚动)
    ['wheel', 'touchmove'].forEach(function (ev) { window.addEventListener(ev, letGo, { passive: true }); });
    window.addEventListener('pointerdown', function (e) { if (e.target === document.documentElement || e.button === 1) letGo(); }, true);
    window.addEventListener('keydown', function (e) { if (/^(Page|Home|End|ArrowUp|ArrowDown|Tab| )/.test(e.key)) letGo(); });
    // F5、手机切走太久被收回的标签页: 重新打开还在原来的地方(被收回的不一定有 pagehide, 切到后台时就先记下)
    function savePlace() { try { sessionStorage.setItem('poly.at', JSON.stringify([window.location.hash, window.scrollY])); } catch (e) { /* 隐私模式 */ } }
    window.addEventListener('pagehide', savePlace);
    document.addEventListener('visibilitychange', function () { if (document.hidden) savePlace(); });
    var resizeRaf = 0;
    window.addEventListener('resize', function () {
      if (resizeRaf) return;
      resizeRaf = requestAnimationFrame(function () { resizeRaf = 0; syncTopHeight(); PB.syncTableFits(); });
    });
    if (typeof ResizeObserver !== 'undefined') new ResizeObserver(syncTopHeight).observe(nodes.top);
    boot();
  }

  // 上次离开时滚到哪(只有刷新、恢复标签页时用; 新打开的从顶上开始)
  function reloadedAt() {
    try {
      var nav = performance.getEntriesByType('navigation')[0], at = JSON.parse(sessionStorage.getItem('poly.at'));
      return nav && nav.type !== 'navigate' && at && at[0] === window.location.hash ? at[1] : null;
    } catch (e) { return null; }
  }
  function boot() {
    // 名单和市场表一起要(index.html 里已经提前要了): 网慢时少等一个来回
    var lists = fetchLists(), at = reloadedAt();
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
      // 名单晚到(接口慢): 先看数据, 到了再把星标、备注名补上
      var late = false;
      return Promise.race([lists, new Promise(function (ok) { setTimeout(function () { late = true; ok(); }, 800); })]).then(function () {
        listen(at);
        if (late) lists.then(function (changed) { if (changed) redrawLists(); });
      });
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
    // 回到看过的页(前进、后退)接着看; 点链接打开的从顶上开始, 哪怕以前看过
    var clicked = linkHash === window.location.hash, byName = clicked && linkWho, wasMarket = market;
    leave();
    if (clicked) stampFrom(prevHash);
    route = { view: p.view, arg: p.arg, params: p.params };
    span = { end: p.end && p.end < PB.meta.today ? p.end : null, days: p.days };
    if (p.market) market = p.market; else market = PB.meta.markets[0].key;
    if (p.badMarket) {
      PB.toast('未找到市场 "' + p.badMarket + '"，已切换到 ' + (PB.ui && PB.ui.marketLabel ? PB.ui.marketLabel(market) : market), true);
      writeHash(true);
    }
    PB.store.set('market', market);
    var nextHash = hashFor(route.view, route.arg, route.params);
    var targetY = clicked ? 0 : scrollMemo[nextHash] != null ? scrollMemo[nextHash] : (scrollMemo[window.location.hash] || 0);
    // 在全部市场、观察列表里点一个人, 打开的可能是别的市场: 顶上的市场跟着换了, 说一声
    if (byName && market !== wasMarket) PB.toast('现在看的是 ' + PB.ui.marketLabel(market) + ', 顶上的市场跟着换了');
    drawHeader();
    render(false, targetY);
  }

  // 画第一页, 开始听键盘, 定时问后台
  function listen(at) {
    document.addEventListener('click', function (e) {
      var a = e.target.closest && e.target.closest('a[href^="#/"]');
      linkHash = a && !newTab(e) ? a.getAttribute('href') : null;
      linkWho = !!a && a.classList.contains('who');
    }, true);
    render(false, at);
    document.addEventListener('keydown', onKey);
    ['pointerdown', 'keydown', 'input'].forEach(function (t) { nodes.main.addEventListener(t, function () { lastInteract = Date.now(); }, true); });
    nodes.main.addEventListener('mousemove', function () { lastMove = Date.now(); }, { passive: true });
    setInterval(poll, 6000);
    // 标签页切回来: 马上问一次(在后台时不问); 名单这段时间可能在别的设备上改过, 也问
    document.addEventListener('visibilitychange', function () { if (!document.hidden) { metaAt = 0; poll(Date.now()); } });
    // 网络恢复了: 也马上问一次, 没打开的那页跟着再开, 不等下一次轮到
    window.addEventListener('online', function () { if (failed) failed.at = 0; poll(); });
    poll();
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
})();
