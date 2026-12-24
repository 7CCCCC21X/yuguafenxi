// 各个页面: 排行榜、全部市场、地址、轮次复盘、单轮、观察列表(对手方在 versus.js)。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt, charts = PB.charts;
  var views = PB.views = PB.views || {};
  var ui = PB.ui = PB.ui || {};

  // ---------- 小部件 ----------
  ui.marketLabel = function (key) {
    var m = (PB.meta.markets || []).filter(function (x) { return x.key === key; })[0];
    return m ? m.label : key;
  };
  ui.displayName = function (wallet, name) {
    var r = PB.remarks[wallet];
    return r || name || PB.names[wallet] || '';
  };
  // 说起一个人时怎么叫: 备注名、昵称, 都没有就短地址
  ui.callName = function (wallet, name) { return ui.displayName(wallet, name) || fmt.addr(wallet); };
  // 让非 button 的可点击元素支持键盘 Tab + Enter/Space 触发
  ui.makeKeyClickable = function (el, fn) {
    if (!el) return el;
    el.setAttribute('tabindex', '0');
    el.setAttribute('role', 'button');
    el.addEventListener('click', fn);
    el.addEventListener('keydown', function (e) {
      if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); fn(e); }
    });
    return el;
  };
  // 下载 CSV(Excel 认 BOM)。note: 第一行的说明("# "开头, 和 /api/export.csv 一样)
  ui.downloadCsv = function (name, rows, note) {
    var text = (note ? '# ' + note.replace(/[\r\n]+/g, ' ') + '\n' : '') + rows.map(function (r) {
      return r.map(function (c) {
        if (c == null) return '';
        if (c.num != null) return c.num;   // 写好了小数位的数: 负数前面不能加 '
        var isNum = typeof c === 'number';
        var s = String(c);
        if (!isNum && (/^[=+\-@|\t\r\n]/.test(s) || /^\s+[=+\-@|]/.test(s))) s = "'" + s;   // 防公式注入
        return /[",\r\n\t;]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s;
      }).join(',');
    }).join('\n');
    var blob = new Blob(['\ufeff' + text], { type: 'text/csv;charset=utf-8' });
    var a = h('a', { href: URL.createObjectURL(blob), download: name });
    document.body.appendChild(a); a.click();
    setTimeout(function () { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
  };
  ui.downloadJson = function (name, data) {
    var blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json;charset=utf-8' });
    var a = h('a', { href: URL.createObjectURL(blob), download: name });
    document.body.appendChild(a); a.click();
    setTimeout(function () { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
  };
  // 一个完整的地址: 前后不能还连着字母、数字(交易哈希是 0x 加 64 位, 不能截出前 40 位当地址); 前面是 %2F 这种转义的认
  var BEFORE = '(?:^|[^0-9a-zA-Z]|%[0-9a-fA-F]{2})', ADDR = BEFORE + '(0x[0-9a-fA-F]{40})(?![0-9a-zA-Z])';
  var TX = new RegExp(BEFORE + '0x[0-9a-fA-F]{64}(?![0-9a-zA-Z])');
  // 主页链接的另一种写法: polymarket.com/@昵称(带地址的由 ADDR 认)
  var PROFILE = 'polymarket\\.com/(?:[a-z]{2}(?:-[a-z]{2,4})?/)?(?:profile/)?(?:@|%40)([^/?#\\s,;"\'<>]+)';
  function linkName(m) { try { return decodeURIComponent(m[1]); } catch (e) { return m[1]; } }
  // 从输入或 Polymarket 主页链接里取地址; 链接里是昵称的取昵称(后台按昵称找)
  ui.extractAddress = function (text) {
    var t = (text || '').trim();
    if (/^[0-9a-fA-F]{40}$/.test(t)) return '0x' + t.toLowerCase();   // 只少了前面的 0x
    var m = t.match(new RegExp(ADDR));
    if (m) return m[1].toLowerCase();
    m = t.match(new RegExp(PROFILE, 'i'));
    return m ? linkName(m) : t;
  };
  // 从多行文本 / URL / CSV 中提取全部不重复的 0x 地址, 和主页链接里的昵称
  ui.extractAddresses = function (text) {
    var re = new RegExp(ADDR, 'g'), seen = Object.create(null), out = [], m;
    function add(x) { var k = x.toLowerCase(); if (!seen[k]) { seen[k] = true; out.push(x); } }
    while ((m = re.exec(text || ''))) add(m[1].toLowerCase());
    re = new RegExp(PROFILE, 'gi');
    while ((m = re.exec(text || ''))) { if (!/^0x[0-9a-f]{40}$/i.test(linkName(m))) add(linkName(m)); }
    return out;
  };
  ui.profileUrl = function (wallet) { return 'https://polymarket.com/profile/' + wallet; };
  ui.profileLink = function (wallet) {
    return h('a.nw', { href: ui.profileUrl(wallet), target: '_blank', rel: 'noopener' }, 'Polymarket 主页 ↗');
  };
  // 鼠标移到名字(带 data-w 的)上, 旁边出现一个小条: 打开它的 Polymarket 主页、复制地址。整个页面共用一个。
  // 触屏没有"移上去", 不出现: 点名字进地址页, 那里有主页链接
  (function () {
    var bar, link, copy, wallet = '', owner = null, next = null, timer = 0, swapped;
    function build() {
      link = ui.profileLink('');
      copy = h('button', { type: 'button', onclick: function () {
        PB.copyTell(wallet, '地址已复制');
      } }, '复制');
      bar = h('div.whobar', link, copy);
      document.body.appendChild(bar);
      // 名字被换掉了(刷新、重新排序、换页): 收起来, 不然小条说的就不是旁边那个人了
      swapped = new MutationObserver(function () { if (owner && !owner.isConnected) { next = null; hide(); } });
    }
    function hide() {
      clearTimeout(timer);
      if (!owner) return;
      owner.classList.remove('hot');
      owner = null;
      swapped.disconnect();
      bar.classList.remove('on');
    }
    function show(el) {
      hide();
      if (!el.isConnected) { next = null; return; }
      if (!bar) build();
      owner = el;
      wallet = el.getAttribute('data-w');
      link.href = ui.profileUrl(wallet);
      copy.title = '复制地址 ' + wallet;
      el.classList.add('hot');
      bar.classList.add('on');
      // 表格里放在名字右边(放不下放左边), 不挡上下几行, 能一个个往下看; 名字右边还有他的数的(轮次复盘的"赚得最多"), 两个中间放不下也放左边, 不盖住那个数。
      // 别处放在名字下面(放不下放上面)
      var r = el.getBoundingClientRect(), bw = bar.offsetWidth, bh = bar.offsetHeight, most = document.documentElement.clientWidth - 8 - bw;
      var cell = el.closest('td'), x = r.right + 6, y = r.top + (r.height - bh) / 2, left = r.left - 6 - bw, duo = el.closest('.duo');
      if (cell && (x > most || (duo && left >= 8 && x + bw > duo.lastElementChild.getBoundingClientRect().left - 2))) x = left;
      if (!cell || x < 8) {
        x = r.left;
        y = r.bottom + 4 + bh > window.innerHeight ? r.top - 4 - bh : r.bottom + 4;
      }
      bar.style.left = Math.max(8, Math.min(x, most)) + 'px';
      bar.style.top = y + 'px';
      swapped.observe(document.getElementById('main'), { childList: true, subtree: true });
    }
    // 停一下才出现, 一路划过去的不闪; 移开了等一下再收, 来得及移到小条上去点
    function head(to) {
      if (to === next) return;
      next = to;
      clearTimeout(timer);
      if (to === owner) return;
      timer = setTimeout(function () { if (to) show(to); else hide(); }, to ? (owner ? 100 : 150) : 250);
    }
    // 滚动停下来时鼠标可能已经在一个名字上了, 那就只有 pointermove
    ['pointerover', 'pointermove'].forEach(function (t) {
      document.addEventListener(t, function (e) {
        // 按着鼠标拖到窗口外面时, 有的浏览器给的是 document, 它没有 closest
        if (e.pointerType === 'mouse') head(bar && bar.contains(e.target) ? owner : e.target.closest ? e.target.closest('[data-w]') : null);
      });
    });
    document.documentElement.addEventListener('mouseleave', function () { head(null); });
    document.addEventListener('pointerdown', function (e) { if (!bar || !bar.contains(e.target)) hide(); });
    document.addEventListener('keydown', function (e) { if (e.key === 'Escape') hide(); });
    window.addEventListener('scroll', function () { next = null; hide(); }, { passive: true, capture: true });
  })();
  // 地址(带备注名 / 昵称), 点了去地址页; opts.market 可指定落点市场
  ui.who = function (wallet, name, opts) {
    opts = opts || {};
    var remark = PB.remarks[wallet];
    var label = remark || name;
    var star = PB.watched[wallet] ? h('span.star', { title: '在观察列表里' }, ' ★') : null;
    // 私钥地址(EOA)直接下单通常来自 API / 程序交易, 标个 API
    var api = PB.wk[wallet] === 'eoa' ? ui.apiTag() : null;
    var linkOpts = opts.market ? { market: opts.market } : undefined;
    var a = h('a.who', { href: PB.link('address', wallet, linkOpts), 'data-w': wallet },
      label ? h('span.wtitle', h('span.wname' + (remark ? '.remark' : ''), label), star) : null,
      h('span.waddr' + (label ? '.sub' : ''), fmt.addr(wallet), label ? null : star, api));
    return a;
  };
  // 钱包类型: 链上查的, 不是推断。私钥钱包高概率为 API / 程序下单
  ui.walletKinds = {
    eoa: { name: '私钥钱包', api: '高概率为 API 用户', tip: '下单的是普通私钥地址(EOA), 链上没有合约。官方网页 / App 下单默认使用平台合约钱包，直接用私钥地址下单通常来自自写程序 / API（也可能含第三方客户端），高概率为 API / 程序交易。' },
    deposit: { name: '存款钱包', api: '看不出是否用 API', tip: 'Polymarket 的存款钱包(2026 年 5 月以后注册的账户)。网页下单和 API 下单用的都是它, 从链上分不出来。' },
    proxy: { name: '邮箱代理钱包', api: '看不出是否用 API', tip: '邮箱 / Magic 登录的老账户的代理钱包。网页下单和 API 下单用的都是它, 从链上分不出来。' },
    safe: { name: 'Safe 钱包', api: '看不出是否用 API', tip: 'MetaMask 等浏览器钱包登录的老账户(Safe 合约钱包)。网页下单和 API 下单用的都是它, 从链上分不出来。' },
    contract: { name: '其他合约', api: '看不出是否用 API', tip: '不是 Polymarket 常见的几种钱包合约, 多半是自己部署的合约在交易(那就是程序交易), 但这里不下结论。' },
    none: { name: '还没部署', api: '看不出', tip: '这个地址链上没有代码、也没发过交易: 多半是还没部署的平台钱包。隔一天会再查一次。' }
  };
  ui.apiTag = function () {
    return h('span.apitag', { title: ui.walletKinds.eoa.tip }, 'API');
  };
  ui.walletTag = function (kind) {
    var k = ui.walletKinds[kind];
    if (!k) return h('span.muted', { title: '还没查到这个地址在链上是什么钱包' }, '钱包类型没查到');
    return h('span.wk' + (kind === 'eoa' ? '.eoa' : ''), { title: k.tip }, k.name + ' · ' + k.api);
  };
  // 交易类型(style.rs): 名字、小标签。lv 是像到什么程度, weak(轮数太少)的淡一些
  ui.styles = function () { return PB.meta.styles || []; };
  ui.styleName = function (kind) {
    if (kind === 'self') return '自成交';
    var k = ui.styles().filter(function (x) { return x.kind === kind; })[0];
    return k ? k.name : '没判断出来';
  };
  // 类型的先后(排序用): 先建好 kind → 序号, 不在比较函数里每次 map + indexOf
  var styleIdx = { src: null, map: {} };
  ui.styleOrder = function (kind) {
    var list = ui.styles();
    if (styleIdx.src !== list) {
      styleIdx = { src: list, map: Object.create(null) };
      list.forEach(function (x, i) { if (!(x.kind in styleIdx.map)) styleIdx.map[x.kind] = i; });
    }
    var i = styleIdx.map[kind];
    return i == null ? 99 : i;
  };
  ui.kindTag = function (kind, lv) {
    if (!kind) return h('span.muted', '–');
    if (kind === 'self') return h('span.tag.flat', '自成交');
    var k = ui.styles().filter(function (x) { return x.kind === kind; })[0];
    if (!k) return h('span.muted', { title: '所选日期的排行榜里没有它, 判断不了' }, '没判断出来');
    return h('span.kind.k-' + kind + (lv === 'weak' ? '.weak' : ''), {
      title: k.name + ': ' + k.meaning + (lv === 'weak' ? '\n(轮数不到 10, 仅供参考)' : '') + '\n按成交行为推断, 不是平台标的身份'
    }, k.name);
  };
  ui.money = function (x, signed) {
    return h('span.num.' + PB.tone(signed === false ? 0 : x), signed === false ? fmt.money(x) : fmt.signed(x));
  };
  ui.card = function (title, body, extra) {
    return h('section.card', title || extra ? h('div.cardhead', title ? h('h3', title) : null, extra ? h('div.cardextra', extra) : null) : null, body);
  };
  ui.stat = function (label, value, sub, cls) {
    return h('div.stat' + (cls ? '.' + cls : ''), h('div.statlabel', label), h('div.statvalue', value), sub ? h('div.statsub', sub) : null);
  };
  // 长页顶上的快捷跳转: [[卡片的 id, 写什么], ……], 只有一项就不放
  ui.jumpbar = function (items) {
    if (items.length < 2) return null;
    return h('div.jumpbar', items.map(function (it) {
      return h('button', { type: 'button', onclick: function () { PB.jumpTo(it[0]); } }, it[1]);
    }));
  };
  // a 占 b 多少: 小的比例多(盘前占成交额、一个地址占全部), 不到 10% 的带一位小数, 免得 0.4% 写成 0%
  ui.share = function (a, b) {
    if (!b) return '–';
    var p = (a || 0) * 100 / b;
    if (!(p > 0)) return '0%';
    if (p < 0.1) return '<0.1%';
    // 10% 以下留一位小数; 先舍入再看, 9.97% 写 10% 不写 10.0%。
    // 90% 以上也留一位, 而且往下取: 盘前预挂的门槛是 99%, 98.96% 写 98.9%, 不写成像是够了门槛的 99%; 99.96% 写 99.9%, 不写 100%
    // 往下取之前加一点容差(百万分之一, 换成千分点是 0.001): 全在盘前的地址, 盘前成交额和成交额分开加, 比出来可能是 99.99999999999997%,
    // 接口给的金额又只留了 4 位小数; 和 src/style.rs 的 share、判断盘前预挂用的容差一样, 页面上的写法和类型对得上
    var r = p < 10 ? Math.round(p * 10) / 10 : p > 90 ? Math.floor(p * 10 + 1e-3) / 10 : Math.round(p);
    return (r < 10 || (r > 90 && r < 100) ? r.toFixed(1) : String(r)) + '%';
  };
  // 盘前成交额(开盘前成交的那部分)占成交额多少
  ui.prePct = ui.share;
  // 表格里的一格盘前成交额: 金额 + 占成交额的比例(没有盘前成交的淡一点; 手机上按它排序时这一列才显示, 只写金额, 不然表太宽)
  ui.preCell = function (pre, vol) {
    if (pre == null) return h('span.muted', '–');
    if (!(pre > 0)) return h('span.muted', '0');
    return h('span.nw', fmt.money(pre, 0), h('small.muted.hide-s', ' ' + ui.prePct(pre, vol)));
  };
  ui.preTip = '盘前成交额: 开盘前(成交时间早于这一轮开盘)成交的金额, 和成交额同一个口径; 小字是占成交额的比例';
  ui.empty = function (text) { return h('p.empty', text); };
  // 填的地址哪里不对(0x 开头的才检查); 没问题返回 null
  ui.addrProblem = function (text) {
    var t = (text || '').trim();
    if (TX.test(t)) return '这是交易哈希(0x 加 64 位), 不是地址(0x 加 40 位)';
    if (!/^0x/i.test(t)) return null;
    if (t.length !== 42) return '地址长度不对: 现在 ' + t.length + ' 位, 应该是 42 位(0x 加 40 个字符), 看看是不是少复制了';
    if (!/^0x[0-9a-fA-F]{40}$/.test(t)) return '地址里有不是 0-9、a-f 的字符';
    return null;
  };
  // 查一个地址的框: 支持粘贴 Polymarket 主页链接自动提取地址。打了一半的字按这一页记住, 后台刷新重画时不丢
  // 打了一半的字, 后台刷新重画时留着; 已经打开了别的人就不留(框里写的要和下面那个人对得上)
  ui.lookupInput = function (placeholder, value) {
    var now = value || '', mem = ui.pageMem('lookup');
    var input = h('input.search', { type: 'search', placeholder: placeholder, value: mem.text != null && mem.over === now ? mem.text : now,
      oninput: function () { Object.assign(ui.pageMem('lookup'), { text: input.value, over: now }); } });
    // 填的是谁; 没填、填得不对的说一声, 返回空
    input.take = function () {
      var v = ui.extractAddress(input.value), bad = v ? ui.addrProblem(v) : '先填一个地址、主页链接或者名字';
      if (v && v !== input.value.trim()) input.value = v;
      if (bad) { PB.toast(bad, !!v); input.focus(); return ''; }
      delete ui.pageMem('lookup').text;
      return v;
    };
    return input;
  };
  // 地址页、对手方页顶上的查找框
  ui.lookupForm = function (view, value, button) {
    var input = ui.lookupInput('填地址(0x…)、Polymarket 主页链接、备注名或昵称', value);
    return h('form.toolbar', { onsubmit: function (e) {
      e.preventDefault();
      var v = input.take();
      if (v) PB.go(view, v);
    } }, input, h('button.primary', { type: 'submit' }, button));
  };
  // 一个人的小方块: 名字 + 短地址(没有名字的只写短地址)
  ui.quickItem = function (href, wallet, label, note) {
    var sub = [label ? fmt.addr(wallet) : '', note || ''].filter(Boolean).join(' · ');
    return h('a.quickitem', { href: href, 'data-w': wallet },
      h('span.qname', label || fmt.addr(wallet), PB.watched[wallet] ? h('span.star', ' ★') : null),
      sub ? h('span.qaddr', sub) : null);
  };
  // 空地址页 / 空对手方页的快捷入口: 最近查看 + 观察列表
  ui.quickWallets = function (view) {
    var recent = PB.recentWallets ? PB.recentWallets() : [];
    var watched = Object.keys(PB.watched || {});
    if (!recent.length && !watched.length) return null;
    var wrap = h('div');
    if (recent.length) {
      var recentGrid = h('div.quickgrid', recent.map(function (x) {
        var nm = ui.displayName(x.wallet, x.name);
        return ui.quickItem(PB.link(view, x.wallet), x.wallet, nm);
      }));
      var clearBtn = h('button.small', { type: 'button', onclick: function () {
        if (PB.clearRecentWallets) PB.clearRecentWallets();
        PB.refresh();
      } }, '清空历史');
      wrap.appendChild(ui.card('最近查看', recentGrid, clearBtn));
    }
    if (watched.length) {
      var watchGrid = h('div.quickgrid', watched.slice(0, 12).map(function (w) {
        return ui.quickItem(PB.link(view, w), w, ui.displayName(w));
      }));
      wrap.appendChild(ui.card('观察列表 (' + watched.length + ')', watchGrid,
        watched.length > 12 ? h('a.small', { href: PB.link('watch') }, '查看全部 →') : null));
    }
    return wrap;
  };
  // 找不到地址 / 名字: 说清楚是哪里不对、下一步怎么办(查找框留在上面, 改了直接再查)
  // hrefOf(地址): 点列出来的人去哪
  ui.lookupError = function (text, msg, hrefOf) {
    var bad = ui.addrProblem(text), byName = !bad && !!(text || '').trim() && !/^0x/i.test(text);
    var box = h('div', h('div.error', h('div', msg), bad ? h('div', bad) : null));
    if (!byName) return box;
    var more = h('p.muted', '正在找名字里带 "' + text + '" 的人 ……');
    box.appendChild(more);
    PB.api('/api/find?' + PB.qs({ q: text })).then(function (d) {
      var hits = d.hits || [], rest = d.total - hits.length;
      if (!hits.length) { more.textContent = '备注名、昵称里也没有带这几个字的。看板只认得统计过的人: 可以改填 0x 地址, 或者粘贴他的 Polymarket 主页链接。'; return; }
      box.replaceChild(ui.card('名字里带 "' + text + '" 的 (' + fmt.int(d.total) + ' 个)', h('div',
        h('div.quickgrid', hits.map(function (x) {
          var label = ui.displayName(x.wallet, x.name);
          return ui.quickItem(hrefOf(x.wallet), x.wallet, label, x.name && x.name !== label ? '昵称 ' + x.name : '');
        })),
        rest > 0 ? h('p.muted', '还有 ' + fmt.int(rest) + ' 个没列出来, 多打几个字再找。') : null)), more);
    }).catch(function () { more.textContent = '昵称要一字不差, 也可以去排行榜里搜一下。'; });
    return box;
  };
  ui.error = function (e) { return h('p.error', '出错了: ' + (e && e.message || e)); };
  ui.seg = function (options, value, onpick) {
    return h('div.seg', options.map(function (o, i) {
      var on = o[0] === value;
      return h('button' + (on ? '.on' : ''), { type: 'button', 'aria-pressed': String(on), onclick: function (e) {
        // 点了以后多半换成一组新的按钮: 光标还停在刚点的那个上, 键盘能接着按
        var box = e.currentTarget.parentNode, at = box.parentNode, n = [].indexOf.call(at.children, box);
        onpick(o[0]);
        var now = at.isConnected && at.children[n];
        if (now && now !== box && now.classList.contains('seg') && now.children[i]) now.children[i].focus({ preventScroll: true });
      } }, o[1]);
    }));
  };
  // "返回某一页"的链接: 就是从那一页点过来的, 用浏览器的返回(回到原来那一行、原来的筛选); 不是的照链接打开
  ui.backOr = function (test) {
    return function (e) { if (!e.ctrlKey && !e.metaKey && !e.shiftKey && PB.backTo(test)) e.preventDefault(); };
  };

  // 弹窗键盘焦点锁(Tab / Shift+Tab 仅在弹窗内循环) + Escape 关闭; 按浏览器"返回"(手机上滑一下)只关弹窗, 不离开这一页
  var modalSeq = 0;
  function mountModal(dialog, focusEl) {
    var prevFocus = document.activeElement;
    var downOnBg = false, typed = false;
    dialog.addEventListener('input', function () { typed = true; });
    // 打开时多记一条同样地址的历史: 返回先退掉它; 用按钮关的, 自己退回去
    var pushed = false;
    try { history.pushState({ modal: true }, ''); pushed = true; } catch (e) { /* 限频: 那就没有这一条 */ }
    function onPop() { pushed = false; close(); }
    window.addEventListener('popstate', onPop);
    var bg = h('div.modal-bg', {
      onpointerdown: function (e) { downOnBg = e.target === bg; },
      onclick: function (e) {
        if (!downOnBg || e.target !== bg) return;
        // 写了字的: 手滑点到外面不算不要了
        if (typed) PB.toast('写的还没保存; 不要了就点"取消"'); else close();
      }
    }, dialog);
    function onKey(e) {
      if (e.key === 'Escape') { e.preventDefault(); close(); return; }
      if (e.key === 'Tab') {
        var list = Array.prototype.slice.call(dialog.querySelectorAll('button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), a[href], [tabindex="0"]'));
        if (!list.length) return;
        var first = list[0], last = list[list.length - 1];
        if (e.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
          e.preventDefault(); last.focus();
        } else if (!e.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {
          e.preventDefault(); first.focus();
        }
      }
    }
    function close() {
      if (!bg.parentNode) return;
      window.removeEventListener('popstate', onPop);
      document.removeEventListener('keydown', onKey);
      bg.parentNode.removeChild(bg);
      if (pushed) history.back();
      if (prevFocus && prevFocus.focus) try { prevFocus.focus(); } catch (e) { /* ignore */ }
    }
    document.addEventListener('keydown', onKey);
    document.body.appendChild(bg);
    if (focusEl && focusEl.focus) {
      focusEl.focus();
      if (focusEl.select) focusEl.select();
    }
    return close;
  }

  // 轻量编辑弹窗(替代 window.prompt): 支持 Escape 取消、Enter 保存、Tab 焦点锁、点击遮罩关闭
  ui.editModal = function (opts) {
    opts = opts || {};
    var titleId = 'pb-modal-title-' + (++modalSeq);
    var input = h('input.modal-input', {
      type: 'text',
      value: opts.value || '',
      placeholder: opts.placeholder || '',
      maxlength: opts.maxLen || null
    });
    var counter = opts.maxLen ? h('div.modal-count', Array.from((opts.value || '').trim()).length + ' / ' + opts.maxLen) : null;
    if (counter) input.addEventListener('input', function () { counter.textContent = Array.from(input.value.trim()).length + ' / ' + opts.maxLen; });
    var saveBtn = h('button.primary', { type: 'submit' }, '保存');
    var close = function () {};
    var cancelBtn = h('button', { type: 'button', onclick: function () { close(); } }, '取消');
    var form = h('form.modal', {
      role: 'dialog',
      'aria-modal': 'true',
      'aria-labelledby': titleId,
      onsubmit: function (e) {
        e.preventDefault();
        if (saveBtn.disabled) return;
        saveBtn.disabled = true;
        Promise.resolve(opts.onSave ? opts.onSave(input.value) : null).then(function () {
          close();
        }).catch(function (err) {
          saveBtn.disabled = false;
          PB.toast((err && err.message) || '保存失败', true);
        });
      }
    },
      h('h3', { id: titleId }, opts.title || '编辑'),
      opts.label ? h('label.modal-label', opts.label) : null,
      input,
      counter,
      h('div.modal-actions', cancelBtn, saveBtn));
    close = mountModal(form, input);
  };

  // 轻量确认弹窗(替代 window.confirm)
  ui.confirmModal = function (opts) {
    opts = opts || {};
    var titleId = 'pb-modal-title-' + (++modalSeq);
    var close = function () {};
    var okBtn = h('button' + (opts.danger ? '.danger' : '.primary'), { type: 'button', onclick: function () {
      if (okBtn.disabled) return;
      okBtn.disabled = true;
      Promise.resolve(opts.onConfirm ? opts.onConfirm() : null).then(function () {
        close();
      }).catch(function (err) {
        okBtn.disabled = false;
        PB.toast((err && err.message) || '操作失败', true);
      });
    } }, opts.confirmText || '确认');
    var cancelBtn = h('button', { type: 'button', onclick: function () { close(); } }, opts.cancelText || '取消');
    var box = h('div.modal', { role: 'alertdialog', 'aria-modal': 'true', 'aria-labelledby': titleId },
      h('h3', { id: titleId }, opts.title || '确认操作'),
      opts.message ? h('p.modal-text', opts.message) : null,
      h('div.modal-actions', cancelBtn, okBtn));
    close = mountModal(box, cancelBtn);
  };

  // 问一声再取消观察(观察备注会一起删掉)。done: 取消掉以后接着做什么。
  // note 是给你看的备注: 服务端现在的和它不一样(别的设备上刚写的)就先不删, 换成新的再问
  ui.askUnwatch = function (wallet, name, note, done) {
    var noteBox = h('span');
    function show(text) {
      note = text || '';
      noteBox.innerHTML = '';
      if (note) noteBox.appendChild(h('span', h('br'), '它的观察备注会一起删掉, 找不回来: ', h('b', note)));
    }
    show(note);
    ui.confirmModal({
      title: '取消观察',
      message: h('span', '确定不再观察 ', h('b', ui.displayName(wallet, name) || fmt.addr(wallet)), ' 吗? 所有市场都不再标 ★。', noteBox),
      confirmText: '确认取消',
      cancelText: '再想想',
      danger: true,
      onConfirm: function () {
        return PB.api('/api/watch', { method: 'POST', body: { wallet: wallet, remove: true, ask: true, seen: note } }).then(function (r) {
          if (!r.note) return done();
          show(r.note);
          throw new Error('它的观察备注刚在别处改过, 看过再点确认');
        });
      }
    });
  };
  // 点 ★ 取消观察: 没写备注的直接取消; 写了的服务端先不删, 问过再删
  ui.unwatch = function (wallet, name, done) {
    return PB.api('/api/watch', { method: 'POST', body: { wallet: wallet, remove: true, ask: true } }).then(function (r) {
      if (r.note) ui.askUnwatch(wallet, name, r.note, done); else return done();
    });
  };

  // 批量加入观察列表弹窗(支持多行地址、Polymarket URL、CSV 粘贴自动提取)
  ui.batchWatchModal = function (onDone) {
    var titleId = 'pb-modal-title-' + (++modalSeq);
    var ta = h('textarea.modal-textarea', { placeholder: '每行一个 0x 地址，或直接粘贴多个 Polymarket 主页链接 / 文本，自动提取去重…' });
    var note = h('input.modal-input', { type: 'text', placeholder: '统一观察备注(可不填)', maxlength: 200 });
    var stat = h('div.modal-count', '已识别 0 个地址');
    var close = function () {};
    var okBtn = h('button.primary', { type: 'submit' }, '批量加入');
    var cancelBtn = h('button', { type: 'button', onclick: function () { close(); } }, '取消');
    ta.addEventListener('input', function () {
      var list = ui.extractAddresses(ta.value);
      var named = list.filter(function (x) { return !/^0x[0-9a-f]{40}$/.test(x); }).length;
      stat.textContent = '已识别 ' + (list.length - named) + ' 个唯一地址' + (named ? '、' + named + ' 个昵称(按昵称找地址)' : '');
    });
    var form = h('form.modal', {
      role: 'dialog',
      'aria-modal': 'true',
      'aria-labelledby': titleId,
      onsubmit: function (e) {
        e.preventDefault();
        if (okBtn.disabled) return;
        var list = ui.extractAddresses(ta.value);
        if (!list.length) { PB.toast('没有识别出合法的 0x 地址', true); ta.focus(); return; }
        okBtn.disabled = true;
        var nVal = note.value.trim();
        var items = list.map(function (w) { return nVal ? { wallet: w, note: nVal } : { wallet: w }; });
        PB.api('/api/watch', { method: 'POST', body: { items: items } })
          .then(function (res) {
            PB.toast('已加入 ' + (res.added || 0) + ' 个' + (res.updated ? ' · 更新 ' + res.updated + ' 个' : '') + (res.skipped ? ' · ' + res.skipped + ' 个昵称没找到(改填地址)' : ''), !!res.skipped);
            return PB.reloadLists();
          })
          .then(function () { close(); if (onDone) onDone(); })
          .catch(function (err) { okBtn.disabled = false; PB.toast((err && err.message) || '批量加入失败', true); });
      }
    },
      h('h3', { id: titleId }, '批量加入观察列表'),
      h('label.modal-label', '粘贴地址列表、Polymarket 主页链接或表格列'),
      ta,
      stat,
      note,
      h('div.modal-actions', cancelBtn, okBtn));
    close = mountModal(form, ta);
  };

  // 后台在跑、停更了(磁盘写满、接口一直不通 ……)、磁盘剩得不多先不补以前的日子(说以前的日子的才给 paused; all: 全部市场的)几种说法;
  // 变了由 app.js 就地换掉, 不用重画
  ui.whenLive = function (live, halted, paused, all) {
    var say = function () { return PB.back.halted ? halted : paused && (PB.back.tight || (all && PB.back.low)) ? paused : live; };
    var el = h('span.livetext', say());
    el.say = say;
    return el;
  };
  // 从 d1 起的这段日期里, 有太早的日子后台不会补: 说清楚从哪天起、为什么; 没有就是 null
  ui.tooOld = function (d1) {
    var m = PB.meta || {};
    if (m.offline || !m.first_day || d1 >= m.first_day) return null;
    return PB.dates.label(m.first_day) + ' 以前的' + (m.keep_days ? '不会补: 缓存只留最近 ' + m.keep_days + ' 天' : '不会自动补: 只补最近 90 天的');
  };

  // 进度: 这段日期里的轮次统计到哪了
  ui.progress = function (p, label) {
    if (!p) return null;
    var done = p.fetched, total = p.total, resolved = p.resolved, days = p.days || [], meta = PB.meta || {};
    var offline = !!meta.offline, first = meta.first_day || '';
    var owes = function (d) { return !d.listed || d.fetched < d.resolved; };
    // 太早的日子后台不会补, 不能说成"正在列、正在拉"
    var soon = days.filter(function (d) { return d.day >= first; });
    var gone = days.filter(function (d) { return d.day < first && owes(d); }).length;
    var unlisted = soon.filter(function (d) { return !d.listed; }).length;
    // 差的都是以前的日子: 磁盘剩得不多时后台先不补
    var past = meta.today && !soon.some(function (d) { return owes(d) && d.day >= PB.dates.add(meta.today, -1); });
    var multi = days.length > 1;
    var at = function (ts) { return fmt.time(ts, multi || (!!days.length && PB.dayOf(ts - 1) !== days[0].day)); };   // 外汇这种一天一轮的, 第二天才收盘
    var parts = [];
    if ((unlisted || gone) && total === 0) {
      parts.push(offline ? '本地缓存中尚无这段日期的轮次' : !unlisted ? '缓存里没有这段日期的轮次'
        : ui.whenLive('正在向 Polymarket 列出这段日期的轮次 ……', '还没列出这段日期的轮次', past && '磁盘剩得不多, 这段日期先不补'));
    } else if (!total && days.length) {
      parts.push('这段日期没有轮次');
    } else {
      // 统计到几点: 用户最想确认的是"刚收盘的那一轮算进来没有"
      parts.push(done ? h('span', '已统计到 ', h('b', at(p.last_fetched)), ' 收盘的那一轮(共 ' + done + ' 轮)') : '还没有统计好的轮次');
      if (done < resolved) {
        var until = '拉成交(最晚 ' + at(p.last_resolved) + ' 收盘), ';
        parts.push(['还有 ' + (resolved - done) + ' 轮已结算', offline ? '(离线模式未拉取)' : ui.whenLive('、正在' + until + '页面会自己更新', '、还没' + until + '后台恢复以后会自己更新', past && '、没拉成交(磁盘剩得不多, 以前的日子先不补)')]);
      }
      else if (total > resolved) parts.push('还有 ' + (total - resolved) + ' 轮没开始或没结算');
      if (unlisted > 0 && total > 0) parts.push('还有 ' + unlisted + ' 天尚未列出轮次，统计暂不完整');
    }
    if (p.flawed) parts.push(h('span.flawtext', { title: FLAW_TIP }, '其中 ' + p.flawed + ' 轮的成交没对上, 数字可能不准'));
    if (offline) parts.push('离线模式，不自动补拉');
    else if (gone) parts.push('缺 ' + gone + ' 天: ' + ui.tooOld(days[0].day));
    var pct = resolved ? Math.round(done * 100 / Math.max(1, resolved)) : 0;
    var busy = !offline && soon.some(owes);
    var note = [PB.dataAt ? '页面数据 ' + fmt.time(PB.dataAt / 1000, false, true) + ' 取' : null, '金额单位 USDC'].filter(Boolean).join(' · ');
    var node = h('div.progress' + (busy ? '.busy' : ''), {
      title: offline ? '当前处于 --offline 只看缓存模式' : '一轮收盘后要等 Polymarket 结算才能统计, 一般半分钟左右; 后台统计好了页面会自己更新'
    }, h('span', label ? label + ': ' : '', parts.map(function (x, i) { return [i ? ' · ' : '', x]; })),
      busy && resolved ? h('div.pbar', h('i', { style: { width: pct + '%' } })) : null,
      h('span.muted.pmeta', note));
    // 后台刷新状态时就地更新这一行(见 app.js 的 freshProgress)
    PB.liveProgress = { el: node, label: label, json: JSON.stringify(p) };
    return node;
  };

  // 这段日期还没统计完(有轮次没拉成交, 或者有几天还没列过轮次): 这时候查不到成交, 不等于没成交
  ui.unfinished = function (p) {
    return !!p && (p.fetched < p.resolved || (p.days || []).some(function (d) { return !d.listed; }));
  };
  ui.noTrade = function (unfinished) {
    return unfinished ? h('span.muted', { title: '这段日期的成交还没统计完, 不一定是没成交' }, '还没统计到') : h('span.muted', '没成交');
  };
  // 几个市场没统计完(后台给的 gaps): "还有 3 个市场没统计完(差 12 轮成交、5 天没列过轮次)"; 都统计完了是 null
  ui.gapsText = function (g) {
    if (!g || !g.markets) return null;
    var parts = [];
    if (g.rounds) parts.push('差 ' + fmt.int(g.rounds) + ' 轮成交');
    if (g.days) parts.push('共差 ' + fmt.int(g.days) + ' 天没列过轮次');
    return '还有 ' + g.markets + ' 个市场在这段日期没统计完(' + parts.join('、') + ')';
  };

  // 所选日期没东西看(一天一轮的市场当天要等收盘, 商品、股指周末休市): 说明 + 一点就能换的日子。dayOnly: 这一页只看一天
  ui.otherDays = function (ctx, text, dayOnly) {
    var prev = PB.dates.add(ctx.end, -1);
    var wider = dayOnly ? 0 : [7, 30].filter(function (n) { return n > ctx.days; })[0];
    return h('div.empty', h('p', text), h('div.emptybtns',
      ctx.days === 1 || dayOnly ? h('button', { type: 'button', onclick: function () { PB.setSpan(prev, ctx.days); } }, '看前一天 (' + PB.dates.label(prev) + ')') : null,
      wider ? h('button', { type: 'button', onclick: function () { PB.setSpan(ctx.end, wider); } }, '看近 ' + wider + ' 天') : null));
  };

  // 成交没对上的轮次(后台核对见 src/audit.rs)
  var FLAW_TIP = '拉到的成交要核对过才算数: 每笔撮合两边都在、份数相等, 所有人的盈亏加起来是 0, 总份数不比 Polymarket 记的少。没对上的后台会隔一阵再查(最多查 3 天)';
  function flawTag(flaw) {
    return flaw ? h('span.tag.wait', { title: '成交没对上: ' + flaw + '。\n' + FLAW_TIP }, '没对上') : null;
  }

  // 图、小表自己的选择(看哪一档、买入还是卖出 ……)也按"这一页"记住, 后台刷新重画时接着用。返回一个对象, 改它的字段就是记住
  ui.pageMem = function (id) {
    var k = (PB.ctxKey || '') + '|' + id;
    return PB.tableMem[k] || (PB.tableMem[k] = {});
  };

  // 最近一次按下鼠标的位置: 分得清是点了一下、还是拖着选字
  var pressed = { x: 0, y: 0 };
  document.addEventListener('mousedown', function (e) { pressed = { x: e.clientX, y: e.clientY }; }, true);

  // 按着 Ctrl / ⌘ 点一行、用鼠标中键点一行: 和点链接一样, 在后台开一个新标签页。开的是 href, 没给就是这一行里的第一个链接; 都没有返回 false
  function rowInNewTab(tr, href) {
    var own = href ? null : tr.querySelector('a[href^="#/"]'), a = own || (href ? h('a', { href: href, hidden: true }) : null);
    if (!a) return false;
    if (!own) document.body.appendChild(a);
    // Firefox 不一定认脚本补的 Ctrl 点击: 直接开
    if (/firefox/i.test(navigator.userAgent)) window.open(a.href, '_blank');
    else a.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, ctrlKey: true, metaKey: true }));
    if (!own) document.body.removeChild(a);
    return true;
  }
  // 能排序的表: cols = [{label, key, num, up, get(row) 排序用, cell(row, i), cls}], opts = {id, limit, rowClick, rowHref, sortKey, desc, urlSort, onSort}
  // rowHref: 点一行打开的不是这一行里的第一个链接时给(新标签页里开的要和直接点的是同一页)
  // up: 第一次点表头从小到大(名次); 别的数字先从大到小。sortKey 不给就是没排序: 传进来的本来就按某一列排好了的, 也写上, 表头看得到箭头
  // id: 这一页里固定的表名(记排序用, 每个调用的地方都给); urlSort: sortKey 来自地址栏, 以地址栏为准, 不用记住的排序
  // 点表头排序, 再点一下反过来。放不下(平板、手机、窄窗口)时 hide-m / hide-s 的列收起来, 点不到表头: 行多的表上面放一个"排序"下拉框,
  // 收起的列也能降序 / 升序排; 正在按它排序的列不收起, 看得到排的是什么(名次列除外: 窄屏上名次写在地址前面)
  ui.table = function (cols, rows, opts) {
    opts = opts || {};
    var state = { key: opts.sortKey || null, desc: opts.desc !== false, limit: opts.limit || 200 };
    var sortable = cols.filter(function (c) { return c.get; });
    var hides = /\bhide-[ms]\b/g;
    var menu = rows.length > 5 && sortable.some(function (c) { return /\bhide-[ms]\b/.test(c.cls || ''); });
    // 排序、显示了多少行按"这一页 + 哪张表"记住: 后台刷新、返回这一页时不会被冲掉(app.js 每次画页面前设 ctxKey)
    var memKey = (PB.ctxKey || '') + '|' + (opts.id || 't' + (PB.tableSeq = (PB.tableSeq || 0) + 1));
    var saved = PB.tableMem && PB.tableMem[memKey];
    if (saved) {
      if (!opts.urlSort) { state.key = saved.key; state.desc = saved.desc; }
      state.limit = Math.max(state.limit, saved.limit);
    }
    function remember() { if (PB.tableMem) PB.tableMem[memKey] = { key: state.key, desc: state.desc, limit: state.limit }; }
    var wrap = h('div.tablewrap');
    // 排好的结果留着: 只是"再显示 300 行"时不用把几千行重排一遍
    var cache = { key: undefined, desc: undefined, out: rows };
    function sorted() {
      if (!state.key) return rows;
      if (cache.key === state.key && cache.desc === state.desc) return cache.out;
      var col = cols.filter(function (c) { return c.key === state.key; })[0];
      if (!col || !col.get) return rows;
      // 每行的排序值先算好(比较函数里不再反复调 get)
      var tmp = rows.map(function (r, i) { return { v: col.get(r), r: r, i: i }; });
      var dir = state.desc ? -1 : 1;
      tmp.sort(function (a, b) {
        var x = a.v, y = b.v;
        if (x == null) return y == null ? a.i - b.i : 1;
        if (y == null) return -1;
        var c = typeof x === 'string' ? x.localeCompare(y) : x - y;
        return c ? c * dir : a.i - b.i;
      });
      cache = { key: state.key, desc: state.desc, out: tmp.map(function (t) { return t.r; }) };
      return cache.out;
    }
    function setSort(key, desc) {
      state.key = key;
      state.desc = desc;
      if (opts.onSort) opts.onSort(state.key, state.desc);
      remember();
      draw();
    }
    // 窄屏用的排序下拉框: 每一列降序 / 升序各一项, 选中的是现在的排序
    function sortMenu() {
      // 没排序(或地址栏里的排序列不认识)时先写"默认顺序", 不然看着像选了第一项
      var known = sortable.some(function (c) { return c.key === state.key; });
      var sel = h('select', { 'aria-label': '排序', onchange: function () { var v = sel.value.split('|'); setSort(v[0], v[1] === 'd'); } },
        known ? null : h('option', { value: '', selected: true, disabled: true }, '默认顺序'),
        sortable.map(function (c) {
          return [['d', '降序 ↓'], ['a', '升序 ↑']].map(function (o) {
            return h('option', { value: c.key + '|' + o[0], selected: c.key === state.key && state.desc === (o[0] === 'd') }, c.label + ' ' + o[1]);
          });
        }));
      return h('div.sortbar', h('label', '排序', sel));
    }
    function draw() {
      var x = wrap.scrollLeft;
      wrap.innerHTML = '';
      if (opts.note) wrap.appendChild(h('p.muted.tnote', opts.note));
      if (menu) wrap.appendChild(sortMenu());
      var list = sorted();
      // 每一列的 class; 正在按它排序的列去掉 hide-m / hide-s
      var cls = cols.map(function (c) {
        var s = c.cls || '';
        if (c.key === state.key && !/\brank\b/.test(s)) s = s.replace(hides, '').trim();
        return s ? '.' + s : '';
      });
      // 能排序的: 点整格都行; 键盘、读屏用里面的按钮(按钮的角色不能直接放在格子上, 那样读屏就不当它是列标题、也不念排序了)
      var head = h('tr', cols.map(function (c, j) {
        var on = state.key === c.key, name = [c.label, on ? (state.desc ? ' ↓' : ' ↑') : ''];
        function doSort() { setSort(c.key, on ? !state.desc : c.num !== false && !c.up); }
        return h('th' + (c.num ? '.num' : '') + (c.get ? '.sortable' : '') + cls[j], {
          'aria-sort': c.get && on ? (state.desc ? 'descending' : 'ascending') : null,
          onclick: c.get ? doSort : null,
          title: c.tip || null
        }, c.get ? h('span', {
          role: 'button',
          tabindex: '0',
          onkeydown: function (e) {
            if (e.key !== 'Enter' && e.key !== ' ') return;
            e.preventDefault();
            doSort();
            // 表重画了: 光标还停在这一列, 接着按能反过来
            var again = wrap.querySelectorAll('thead th')[j].querySelector('[role="button"]');
            if (again) again.focus();
          }
        }, name) : name);
      }));
      var body = h('tbody', list.slice(0, state.limit).map(function (r, i) {
        var tr = h('tr' + (opts.rowClick ? '.click' : '') + (opts.rowClass ? opts.rowClass(r) : ''),
          opts.rowClick ? { tabindex: '0' } : null,
          cols.map(function (c, j) {
            return h('td' + (c.num ? '.num' : '') + cls[j], c.cell(r, i));
          }));
        if (opts.rowClick) {
          var newTab = function () { return rowInNewTab(tr, opts.rowHref && opts.rowHref(r)); };
          tr.addEventListener('mousedown', function (e) { if (e.button === 1 && !e.target.closest('a')) e.preventDefault(); });   // 中键: 不要出现自动滚动的圆圈
          tr.addEventListener('auxclick', function (e) { if (e.button === 1 && !e.target.closest('a')) newTab(); });
          tr.addEventListener('click', function (e) {
            if (e.target.closest('a,button,input,.editable')) return;
            if ((e.ctrlKey || e.metaKey) && newTab()) return;
            // 拖着选这一行里的字(想复制一个数), 松开时浏览器也报一次点击: 不打开。在选中的字上点一下(没拖)的还是打开
            var sel = window.getSelection && window.getSelection();
            var dragged = Math.abs(e.clientX - pressed.x) + Math.abs(e.clientY - pressed.y) > 4;
            if (dragged && sel && !sel.isCollapsed && tr.contains(sel.anchorNode)) return;
            opts.rowClick(r);
          });
          tr.addEventListener('keydown', function (e) {
            if (e.target !== tr) return;
            if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); opts.rowClick(r); }
          });
        }
        return tr;
      }));
      wrap.appendChild(h('table.tbl', h('thead', head), body));
      if (list.length > state.limit) {
        wrap.appendChild(h('div.more', h('button', { type: 'button', onclick: function () {
          var from = state.limit;
          state.limit += 300;
          remember();
          draw();
          // 按钮没了: 键盘接着从新出来的第一行走
          var next = wrap.querySelectorAll('tbody tr')[from];
          if (next && opts.rowClick) next.focus({ preventScroll: true });
        } }, '再显示 ' + Math.min(300, list.length - state.limit) + ' 行(共 ' + list.length + ' 行)')));
      }
      if (!list.length) wrap.appendChild(ui.empty(opts.empty || '没有数据'));
      if (x) wrap.scrollLeft = x;
      if (PB.fitTables) PB.fitTables();
    }
    draw();
    return wrap;
  };

  function winnerTag(w) {
    if (!w) return h('span.tag.wait', '未结算');
    if (w === 'Up') return h('span.tag.up', '▲ Up');
    if (w === 'Down') return h('span.tag.down', '▼ Down');
    if (w === '平') return h('span.tag.tie', '＝ 平');
    return h('span.tag.flat', w);
  }
  ui.winnerTag = winnerTag;

  // 全部市场补几天以前的, 大约要多久、占多少磁盘(110 个市场一天约 3 分钟、0.2 GB); 差得不多的不用说
  function fillCost(pending) {
    var days = pending.reduce(function (a, m) { return a + Math.max(0, (m.total_days || 0) - (m.listed_days || 0)); }, 0) / 110;
    if (days < 3) return '';
    return ', 补完大约要 ' + (days < 20 ? Math.max(10, Math.round(days * 3 / 5) * 5) + ' 分钟' : (days * 3 / 60).toFixed(1) + ' 小时') + '、' + (days * 0.2).toFixed(1) + ' GB 磁盘';
  }
  function spanLabel(ctx) {
    return ctx.d1 === ctx.d2 ? PB.dates.label(ctx.d2) : ctx.d1.slice(5) + ' ~ ' + ctx.d2.slice(5) + '(' + ctx.days + ' 天)';
  }
  function marketInfo(key) { return (PB.meta.markets || []).filter(function (x) { return x.key === key; })[0] || {}; }
  function marketSecs(key) { return marketInfo(key).secs || 0; }
  // 这段日期每天都列过了、一轮也没有: 不是"还没统计好", 等也不会来(商品、股指、个股、外汇周末和节假日休市)。不是这样返回空
  function noRounds(key, p) {
    var days = (p && p.days) || [], kind = marketInfo(key).kind;
    if (!days.length || p.total || days.some(function (d) { return !d.listed; })) return '';
    return '这段日期没有轮次' + (kind && kind !== '加密货币' ? ': ' + kind + '只在交易日开, 周末、节假日休市' : '');
  }
  ui.noRounds = noRounds;

  // ---------- 排行榜 ----------
  views.board = {
    title: '排行榜',
    keepsParams: true,
    load: function (ctx) { return PB.api('/api/board?' + PB.qs({ market: ctx.market, end: ctx.end, days: ctx.days }), { signal: ctx.signal }); },
    render: function (ctx, data, el) {
      var s = data.summary, rows = data.rows;
      rows.forEach(function (r, i) { r.rank = i + 1; });
      var q = ctx.params.q || '', minRounds = +(ctx.params.min || 0), onlyWatch = ctx.params.w === '1', kindSel = ctx.params.k || '', wkSel = ctx.params.wk || '';
      // 排序写进地址栏(s=vol 从大到小, s=pnl.up 从小到大): 刷新、返回、分享都还是这个排序
      var sortParam = (ctx.params.s || '').split('.');
      var curSortKey = sortParam[0] || null, curSortDesc = sortParam[1] !== 'up';
      function presetOf() {
        if (curSortKey === 'pnl' && !curSortDesc) return 'pnl.up';
        if (curSortKey === 'vol' && curSortDesc) return 'vol';
        if (!curSortKey || (curSortKey === 'rank' && !curSortDesc) || (curSortKey === 'pnl' && curSortDesc)) return '';
        return null;
      }
      var boardTitle = h('h2');
      var presetWrap = h('div.headbtns');
      // 名次总是按盈亏排的: 看亏损榜、成交额榜时写明白, 不然第一行写着几千名, 看不懂
      var rankCol = { key: 'rank', num: true, up: true, get: function (r) { return r.rank; }, cell: function (r) { return String(r.rank); }, cls: 'rank hide-s' };
      function drawPreset() {
        var cur = presetOf();
        rankCol.label = cur === '' ? '名次' : '盈亏名次';
        boardTitle.textContent = ui.marketLabel(ctx.market) + ' · ' + (cur === 'pnl.up' ? '亏损排行榜' : cur === 'vol' ? '成交额排行榜' : '盈利排行榜');
        presetWrap.innerHTML = '';
        presetWrap.appendChild(ui.seg([['', '盈利榜'], ['pnl.up', '亏损榜'], ['vol', '成交额榜']], cur, function (v) {
          if (v === '') { curSortKey = null; curSortDesc = true; PB.setParams({ s: '' }); }
          else if (v === 'pnl.up') { curSortKey = 'pnl'; curSortDesc = false; PB.setParams({ s: 'pnl.up' }); }
          else if (v === 'vol') { curSortKey = 'vol'; curSortDesc = true; PB.setParams({ s: 'vol' }); }
          drawPreset();
          apply();
        }));
      }
      drawPreset();
      el.appendChild(h('div.pagehead',
        boardTitle,
        h('div.pagesub', spanLabel(ctx) + ' · 时区 ' + PB.meta.tz + ' · 手续费按费率估算, 不含返佣'),
        presetWrap));
      el.appendChild(ui.progress(data.progress));
      // 一轮都没统计好(一天一轮的市场当天要等收盘): 不摆一排 0, 直接给能看的日子
      if (!rows.length) {
        el.appendChild(ui.card(null, ui.otherDays(ctx, noRounds(ctx.market, data.progress) || '这段日期还没有统计好的轮次' + (marketSecs(ctx.market) >= 86400 ? ': 这个市场一天一轮, 收盘、结算以后才算进来' : ''))));
        return;
      }
      var flat = s.addresses - s.winners - s.losers;
      el.appendChild(h('div.stats',
        ui.stat('地址', fmt.int(s.addresses), fmt.int(s.winners) + ' 个赚 · ' + fmt.int(s.losers) + ' 个亏' + (flat > 0 ? ' · ' + fmt.int(flat) + ' 个持平' : '')),
        ui.stat('成交额', fmt.compact(s.volume) + ' USDC', '按吃单那一边算'),
        ui.stat('盘前成交额', fmt.compact(s.pre_volume) + ' USDC', '占成交额 ' + ui.prePct(s.pre_volume, s.volume) + ' · 开盘前成交的'),
        ui.stat('赚钱的地址共赚', fmt.compact(s.gain), s.winners ? '人均赚 ' + fmt.compact(s.gain / s.winners) : '暂无', 'gain'),
        ui.stat('估算手续费', fmt.compact(s.fees), '只收吃单的'),
        ui.stat('已统计轮数', fmt.int(data.progress.fetched), '共 ' + fmt.int(data.progress.total) + ' 轮')));
      var search = h('input.search', { type: 'search', placeholder: '搜地址 / 备注名 / 昵称', value: q });
      var minSel = h('select', [0, 2, 5, 10, 20, 50].map(function (n) { return h('option', { value: n, selected: n === minRounds }, n ? '至少 ' + n + ' 轮' : '轮数不限'); }));
      var watchBox = h('label.check', h('input', { type: 'checkbox', checked: onlyWatch }), '只看观察的');
      var kindBox = h('select', { title: '交易类型' }, [h('option', { value: '' }, '全部类型')].concat(ui.styles().map(function (k) {
        return h('option', { value: k.kind, selected: k.kind === kindSel }, k.name);
      })));
      // 钱包类型(链上查的): 私钥钱包高概率为 API / 程序下单
      var nApi = rows.filter(function (r) { return r.wk === 'eoa'; }).length, nChecked = rows.filter(function (r) { return r.wk; }).length;
      var wkBox = h('select', { title: '钱包类型(链上查的): 私钥钱包高概率为 API / 程序下单; 平台钱包(存款 / 邮箱代理 / Safe)从链上看不出' },
        [['', '全部钱包'], ['api', 'API 用户 (' + nApi + ')'], ['platform', '平台钱包']].map(function (o) {
          return h('option', { value: o[0], selected: o[0] === wkSel }, o[1]);
        }));
      var filterStat = h('span.filter-stat.muted');
      var resetBtn = h('button.small', { type: 'button', onclick: function () {
        search.value = '';
        minSel.value = '0';
        kindBox.value = '';
        wkBox.value = '';
        watchBox.firstChild.checked = false;
        apply();
      } }, '重置筛选');
      var exportSlot = h('span');
      var tableBox = h('div');
      function starFace(btn, on) {
        btn.classList.toggle('on', on);
        btn.textContent = on ? '★' : '☆';
        btn.title = on ? '点击取消观察' : '点击加入观察列表';
        btn.setAttribute('aria-label', on ? '取消观察' : '加入观察');
      }
      var boardCols = [
        { label: '', key: 'star', cls: 'starcol', cell: function (r) {
          var btn = h('button.starbtn', { type: 'button', 'data-star': r.wallet, onclick: function (e) {
            e.stopPropagation();
            if (btn.disabled) return;
            btn.disabled = true;
            var was = !!PB.watched[r.wallet];
            function changed() {
              if (was) delete PB.watched[r.wallet]; else PB.watched[r.wallet] = true;
              PB.toast((was ? '已取消观察: ' : '已加入观察列表: ') + ui.callName(r.wallet, r.name));
              // 等回复的这一会儿表可能重新排过: 改的是现在表里他那一行
              var now = tableBox.querySelector('[data-star="' + r.wallet + '"]');
              if (now) starFace(now, !was);
              return PB.reloadLists().then(function () {
                if (!el.isConnected) return;
                if (watchBox.firstChild.checked) { apply(); return; }
                // 名字后面的小星标跟着变
                now = tableBox.querySelector('[data-star="' + r.wallet + '"]');
                var name = now && now.closest('tr').querySelector('a.who');
                if (name) name.replaceWith(ui.who(r.wallet, r.name));
              });
            }
            (was ? ui.unwatch(r.wallet, r.name, changed)
              : PB.api('/api/watch', { method: 'POST', body: { wallet: r.wallet } }).then(changed))
              .catch(function (err) { PB.toast((err && err.message) || '操作失败', true); })
              .then(function () { btn.disabled = false; });
          } });
          starFace(btn, !!PB.watched[r.wallet]);
          return btn;
        } },
        rankCol,
        // 手机上名次那一列收起来, 写在地址前面
        { label: '地址', key: 'who', cell: function (r) {
          return h('div', h('span.nw', h('span.show-s.muted', '#' + r.rank + ' '), ui.who(r.wallet, r.name)),
            // 手机上轮数、胜率那两列也收起来了: 写在名字下面, 不用一个个点进去看
            h('div.show-s.rsub', r.rounds + ' 轮 · 胜率 ' + fmt.pct(r.wins, r.rounds)));
        } },
        { label: '盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
        { label: '轮数', key: 'rounds', num: true, get: function (r) { return r.rounds; }, cell: function (r) { return String(r.rounds); }, cls: 'hide-s' },
        { label: '类型', key: 'kind', num: false, get: function (r) { return ui.styleOrder(r.kind); }, cell: function (r) { return ui.kindTag(r.kind, r.lv); },
          tip: '按成交行为推断像哪类交易者(做市商、散户……), 不是平台标的身份; 淡的是轮数太少、仅供参考。点地址进去看依据' },
        { label: '成交额', key: 'vol', num: true, get: function (r) { return r.volume; }, cell: function (r) { return fmt.money(r.volume, 0); }, cls: 'hide-s' },
        { label: '盘前成交', key: 'pre', num: true, tip: ui.preTip + '(这个地址: 挂单 + 吃单)', get: function (r) { return r.pre_volume; }, cell: function (r) { return ui.preCell(r.pre_volume, r.volume); }, cls: 'hide-m' },
        { label: '胜率', key: 'win', num: true, get: function (r) { return r.wins / Math.max(1, r.rounds); }, cell: function (r) { return fmt.pct(r.wins, r.rounds); }, cls: 'hide-s' },
        { label: '挂单占比', key: 'maker', num: true, tip: '挂单(maker)成交额占这个地址成交额的比例', get: function (r) { return r.maker / Math.max(1e-9, r.volume); }, cell: function (r) { return fmt.pct(r.maker, r.volume); }, cls: 'hide-s' },
        { label: '手续费', key: 'fee', num: true, get: function (r) { return r.fee; }, cell: function (r) { return fmt.money(r.fee); }, cls: 'hide-m' },
        { label: '最后成交', key: 'last', num: true, get: function (r) { return r.last_ts; }, cell: function (r) { return fmt.time(r.last_ts, ctx.days > 1 || PB.dayOf(r.last_ts) !== ctx.d2); }, cls: 'hide-m' }
      ];
      // 导出现在看到的这些(筛过、排过的), 第一行写清楚是什么、统计到哪
      function exportCsv(list) {
        var outList = list.slice();
        if (curSortKey) {
          var col = boardCols.filter(function (c) { return c.key === curSortKey; })[0];
          if (col && col.get) {
            var dir = curSortDesc ? -1 : 1;
            outList.sort(function (a, b) {
              var x = col.get(a), y = col.get(b);
              if (x == null) return y == null ? 0 : 1;
              if (y == null) return -1;
              var c = typeof x === 'string' ? x.localeCompare(y) : x - y;
              return c * dir;
            });
          }
        }
        // 和 /api/export.csv 同一种取法
        function n2(x) { return { num: (Math.round((x || 0) * 100) / 100).toFixed(2) }; }
        function n4(x) { return { num: (x || 0).toFixed(4) }; }
        var head = ['名次', '地址', '备注名', '昵称', '盈亏(USDC)', '成交额', '轮数', '赚钱的轮数', '胜率', '估算手续费', '挂单成交额', '吃单成交额', '盘前成交额', '交易类型', '钱包类型'];
        var csvRows = [head].concat(outList.map(function (r) {
          var wk = r.wk && ui.walletKinds[r.wk] ? ui.walletKinds[r.wk].name + (r.wk === 'eoa' ? '(API)' : '') : '';
          var win = r.rounds ? r.wins * 100 / r.rounds : 0;
          var winPct = (win > 99.9 && win < 100 ? 99.9 : Math.round(win * 10) / 10).toFixed(1) + '%';   // 没到 100% 的不写成 100.0%
          return [
            r.rank, r.wallet, PB.remarks[r.wallet] || '', r.name || '',
            n4(r.pnl), n2(r.volume), r.rounds, r.wins, winPct, n4(r.fee), n2(r.maker), n2(r.taker), n2(r.pre_volume),
            ui.styleName(r.kind) + (r.lv === 'weak' ? '(仅供参考)' : ''), wk
          ];
        }));
        var p = data.progress, now = Date.now() / 1000;
        var left = (p.days || []).filter(function (x) { return !x.listed; }).length;
        ui.downloadCsv('poly-rank-' + ctx.market + '-' + (ctx.d1 === ctx.d2 ? ctx.d2 : ctx.d1 + '_' + ctx.d2) + (list.length < rows.length ? '-filtered' : '') + '.csv', csvRows,
          'Polymarket ' + ui.marketLabel(ctx.market) + ' 排行榜 ' + ctx.d1 + ' ~ ' + ctx.d2 + ' (时区 ' + PB.meta.tz + '); 已统计 ' + p.fetched + ' / ' + p.total + ' 轮'
          + (p.fetched ? '、到 ' + fmt.time(p.last_fetched, true) + ' 收盘的那一轮' : '') + (p.resolved > p.fetched ? '、还差 ' + (p.resolved - p.fetched) + ' 轮' : '') + (left ? '、还有 ' + left + ' 天没列过轮次' : '')
          + '; ' + PB.dayOf(now) + ' ' + fmt.time(now) + ' 导出; 手续费为按费率估算' + (list.length < rows.length ? '; 只有筛出的 ' + list.length + ' 个地址(一共 ' + rows.length + ' 个)' : ''));
      }
      function apply() {
        var text = search.value.trim().toLowerCase(), min = +minSel.value, w = watchBox.firstChild.checked, kind = kindBox.value, wk = wkBox.value;
        PB.setParams({ q: search.value.trim(), min: min || '', w: w ? '1' : '', k: kind, wk: wk });
        drawWho(kind);
        var list = rows.filter(function (r) {
          if (min && r.rounds < min) return false;
          if (kind && r.kind !== kind) return false;
          if (wk === 'api' && r.wk !== 'eoa') return false;
          if (wk === 'platform' && ['deposit', 'proxy', 'safe'].indexOf(r.wk) < 0) return false;
          if (w && !PB.watched[r.wallet]) return false;
          if (!text) return true;
          var nm = ((PB.remarks[r.wallet] || '') + ' ' + (r.name || '')).toLowerCase();
          return r.wallet.indexOf(text) >= 0 || nm.indexOf(text) >= 0;
        });
        var activeFilter = !!(text || min || kind || wk || w);
        filterStat.textContent = activeFilter ? '筛出 ' + fmt.int(list.length) + ' / ' + fmt.int(rows.length) + ' 个地址' : '';
        filterStat.hidden = !activeFilter;
        resetBtn.hidden = !activeFilter;
        exportSlot.innerHTML = '';
        exportSlot.appendChild(h('button', {
          type: 'button', disabled: !list.length, title: '导出下面这张榜(按现在的筛选和排序)', onclick: function () { exportCsv(list); }
        }, '导出 CSV' + (list.length < rows.length ? ' (筛出的 ' + fmt.int(list.length) + ' 个)' : '')));
        tableBox.innerHTML = '';
        tableBox.appendChild(ui.table(boardCols, list, {
          id: 'main', limit: 200, note: wk && nChecked < rows.length ? '钱包类型已查 ' + nChecked + ' / ' + rows.length + ' 个地址(' + (PB.meta.offline ? '离线模式不会接着查' : '后台在查, 成交额大的先查') + ')' : null,
          sortKey: curSortKey || 'pnl', desc: curSortDesc, urlSort: true,
          onSort: function (key, desc) {
            curSortKey = key; curSortDesc = desc;
            PB.setParams({ s: (key === 'rank' && !desc) || (key === 'pnl' && desc) ? '' : key + (desc ? '' : '.up') });
            drawPreset();
          },
          rowClick: function (r) { PB.go('address', r.wallet); }, empty: '没有符合条件的地址'
        }));
      }
      // 谁在赚钱: 各类交易者各自赚了还是亏了; 点一行, 下面的榜单只看这一类
      var whoBox = h('div');
      var whoSort = PB.store.get('whoSort', { key: 'o', desc: false });
      // 各类的合计只跟 rows 有关: 算一次; 搜索框打字时选的类型没变就不重画这张表
      var whoList = null, whoKind;
      function drawWho(kind) {
        if (whoList && kind === whoKind) return;
        whoKind = kind;
        whoBox.innerHTML = '';
        if (!rows.length) return;
        if (!whoList) {
          var groups = {};
          rows.forEach(function (r) {
            var g = groups[r.kind] || (groups[r.kind] = { kind: r.kind, n: 0, win: 0, pnl: 0, volume: 0, pre: 0 });
            g.n++; g.pnl += r.pnl; g.volume += r.volume; g.pre += r.pre_volume || 0;
            if (r.pnl > 0) g.win++;
          });
          whoList = ui.styles().map(function (k) { return groups[k.kind] || { kind: k.kind, n: 0, win: 0, pnl: 0, volume: 0, pre: 0 }; });
        }
        var list = whoList;
        whoBox.appendChild(ui.table([
          { label: '类型', key: 'o', num: false, get: function (g) { return ui.styleOrder(g.kind); }, cell: function (g) {
            return h('span.nw', ui.kindTag(g.kind), g.kind === kind ? h('span.tag.cur', '正在看') : null);
          } },
          { label: '地址数', key: 'n', num: true, get: function (g) { return g.n; }, cell: function (g) { return fmt.int(g.n); } },
          { label: '盈利占比', key: 'w', num: true, get: function (g) { return g.n ? g.win / g.n : -1; }, cell: function (g) { return g.n ? fmt.pct(g.win, g.n) : '–'; }, tip: '这一类里在赚钱的地址占多少' },
          { label: '合计盈亏', key: 'p', num: true, get: function (g) { return g.pnl; }, cell: function (g) { return g.n ? ui.money(g.pnl) : h('span.muted', '–'); } },
          { label: '平均每个', key: 'a', num: true, cls: 'hide-s', get: function (g) { return g.n ? g.pnl / g.n : null; }, cell: function (g) { return g.n ? ui.money(g.pnl / g.n) : h('span.muted', '–'); } },
          { label: '成交额', key: 'v', num: true, cls: 'hide-m', get: function (g) { return g.volume; }, cell: function (g) { return fmt.money(g.volume, 0); } },
          { label: '盘前成交', key: 'pre', num: true, cls: 'hide-m', tip: ui.preTip + '(这一类地址的挂单 + 吃单)', get: function (g) { return g.n ? g.pre : null; },
            cell: function (g) { return g.n ? ui.preCell(g.pre, g.volume) : h('span.muted', '–'); } }
        ], list, {
          id: 'who', sortKey: whoSort.key, desc: whoSort.desc,
          onSort: function (key, desc) { whoSort = { key: key, desc: desc }; PB.store.set('whoSort', whoSort); },
          rowClick: function (g) { if (!g.n) return; kindBox.value = g.kind === kind ? '' : g.kind; apply(); },
          rowClass: function (g) { return g.n ? '' : '.dim'; }
        }));
      }
      // 第一次来默认收着(只留一行结论), 不然榜单被挤到第一屏下面; 展开过就记住
      var whoOpen = PB.store.get('whoOpen', false);
      var sums = {};
      rows.forEach(function (r) { sums[r.kind] = (sums[r.kind] || 0) + r.pnl; });
      var kinds = Object.keys(sums).sort(function (a, b) { return sums[b] - sums[a]; });
      var best = kinds[0], worst = kinds[kinds.length - 1];
      var whoBtn = h('button.small', { type: 'button', onclick: function () { toggleWho(); } }, whoOpen ? '收起' : '展开');
      function toggleWho() { whoOpen = !whoOpen; PB.store.set('whoOpen', whoOpen); whoCard.classList.toggle('folded', !whoOpen); whoBtn.textContent = whoOpen ? '收起' : '展开'; }
      var whoSum = best ? ui.makeKeyClickable(h('span.whosum', { title: '展开看每一类' },
        '赚得最多: ', ui.kindTag(best), ' ', ui.money(sums[best]),
        worst !== best ? [' · 亏得最多: ', ui.kindTag(worst), ' ', ui.money(sums[worst])] : null), toggleWho) : null;
      var whoCard = ui.card('谁在赚钱', h('div', whoBox, h('p.muted', '按成交行为推断的交易类型(见地址页的"交易类型"和"说明"), 不是平台标的身份 · 点一行, 下面的榜单只看这一类(再点一次看全部)')),
        h('span', whoSum, ' ', whoBtn));
      if (!whoOpen) whoCard.classList.add('folded');
      if (rows.length) el.appendChild(whoCard);
      var timer = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(timer); });
      // 防抖: 200ms 后才筛; 那时页面已经换掉了(el 不在文档里)就什么都别做, 不然会把 q/min/k 写进下一页的地址栏
      search.addEventListener('input', function () { clearTimeout(timer); timer = setTimeout(function () { if (!el.isConnected) return; apply(); }, 200); });
      minSel.addEventListener('change', apply);
      kindBox.addEventListener('change', apply);
      wkBox.addEventListener('change', apply);
      watchBox.firstChild.addEventListener('change', apply);
      el.appendChild(h('div.toolbar', search, minSel, kindBox, wkBox, watchBox, filterStat, resetBtn, h('span.grow'), exportSlot));
      el.appendChild(tableBox);
      apply();
    }
  };

  // ---------- 全部市场 ----------
  var allMemo = null;   // 最近取过的整张榜: {key, at, data}
  views.all = {
    title: '全部市场',
    keepsParams: true,
    load: function (ctx) {
      // 整张榜好几 MB: 点开、换一个地址时, 取过的接着用, 只取那个地址的; 画完以后 app.js 去问变没变, 变了才重新取
      var key = ctx.end + '|' + ctx.days;
      var main = !ctx.fresh && allMemo && allMemo.key === key ? Promise.resolve(allMemo)
        : PB.api('/api/overall?' + PB.qs({ end: ctx.end, days: ctx.days }), { signal: ctx.signal }).then(function (x) { return (allMemo = { key: key, at: Date.now(), data: x }); });
      var one = ctx.params.a ? PB.api('/api/overall?' + PB.qs({ end: ctx.end, days: ctx.days, address: ctx.params.a }), { signal: ctx.signal }).catch(function (e) {
        if (!PB.badAsk(e)) throw e;
        return { error: e.message };
      }) : Promise.resolve(null);
      return Promise.all([main, one]).then(function (x) { return { main: x[0].data, one: x[1], at: x[0].at }; });
    },
    render: function (ctx, data, el) {
      var main = data.main;
      // 按盈亏 / 按成交额排名(by=vol), 写在链接里
      var byVol = ctx.params.by === 'vol';
      var totalVol = main.markets.reduce(function (a, m) { return a + m.volume; }, 0);
      var totalPre = main.markets.reduce(function (a, m) { return a + (m.pre_volume || 0); }, 0);
      el.appendChild(h('div.pagehead', h('h2', byVol ? '全部市场 · 成交额排名' : '全部市场 · 合起来的盈亏'), h('div.pagesub', spanLabel(ctx) + ' · 看板管的 ' + main.markets.length + ' 个市场 · 金额单位 USDC')));
      var pending = main.markets.filter(function (m) {
        return m.fetched < m.resolved || (m.total_days && m.listed_days < m.total_days);
      });
      var offline = !!(PB.meta && PB.meta.offline);
      if (pending.length) el.appendChild(h('div.progress' + (offline ? '' : '.busy'), h('span', '还有 ' + pending.length + ' 个市场数据不完整(' + pending.slice(0, 4).map(function (m) {
        var parts = [];
        if (m.resolved > m.fetched) parts.push('差 ' + (m.resolved - m.fetched) + ' 轮');
        if (m.total_days && m.listed_days < m.total_days) parts.push('差 ' + (m.total_days - m.listed_days) + ' 天列轮次');
        return m.label + ' ' + parts.join('、');
      }).join('、') + (pending.length > 4 ? ' ……' : '') + ')', offline ? ' · 离线模式，不自动补拉'
        : ui.whenLive(', 页面会自己更新' + fillCost(pending), ', 后台恢复以后会自己更新', ', 磁盘剩得不多, 以前的日子先不补', true))));
      var early = ui.tooOld(ctx.d1);
      if (early) el.appendChild(h('div.progress', early));
      // 一个地址
      var input = ui.lookupInput('搜地址 / 主页链接 / 备注名 / 昵称，查跨市场盈亏', ctx.params.a);
      // 展开一个人的: 多一条历史, 按返回(或者"收起")回到榜上原来那一行
      function openOne(w) { if (w !== ctx.params.a) PB.go('all', '', Object.assign({}, ctx.params, { a: w })); else window.scrollTo(0, 0); }
      function oneHref(r) { return PB.link('all', '', { params: Object.assign({}, ctx.params, { a: r.wallet }) }); }
      function closeOne() {
        var list = PB.link('all', '', { params: Object.assign({}, ctx.params, { a: '' }) });
        if (!PB.backTo(function (from) { return from === list; })) PB.setParams({ a: '' }, true, true);
      }
      var form = h('form.toolbar', { onsubmit: function (e) {
        e.preventDefault();
        if (!input.value.trim() && ctx.params.a) { closeOne(); return; }
        var v = input.take();
        if (v) openOne(v);
      } }, input, h('button.primary', { type: 'submit' }, '查看'),
        ctx.params.a ? h('button', { type: 'button', onclick: closeOne }, '收起') : null);
      el.appendChild(form);
      if (data.one) {
        if (data.one.error) el.appendChild(ui.lookupError(ctx.params.a, data.one.error, function (w) { return PB.link('all', '', { params: Object.assign({}, ctx.params, { a: w }) }); }));
        else el.appendChild(oneAddress(ctx, data.one, byVol));
      }
      // 地址榜
      var rows = main.rows || [];
      // 地址占多少: 地址的成交额买卖两边都算(挂单 + 吃单), 分母就用所有地址成交额之和, 所有地址加起来正好 100%。
      // 不能除以上面的"全部成交额"(只算吃单那一边): 两边都在分子里的撮合会算两次; Up、Down 互补成交时挂单方按它自己那边的价格算, 还会更多
      var sideTotal = rows.reduce(function (a, r) { return a + r.volume; }, 0);
      var traded = main.markets.filter(function (m) { return m.volume > 0; }).length;
      var volStats = [
        ui.stat('全部成交额', fmt.compact(totalVol) + ' USDC', '按吃单那一边算, ' + traded + ' 个市场'),
        ui.stat('盘前成交额', fmt.compact(totalPre) + ' USDC', '占全部成交额 ' + ui.prePct(totalPre, totalVol) + ' · 开盘前成交的')];
      if (!byVol && rows.length) {
        var won = rows.filter(function (r) { return r.pnl > 0; }), lost = rows.filter(function (r) { return r.pnl < 0; }).length;
        var gain = won.reduce(function (a, r) { return a + r.pnl; }, 0), even = rows.length - won.length - lost;
        el.appendChild(h('div.stats', volStats,
          ui.stat('地址', fmt.int(rows.length), fmt.int(won.length) + ' 个赚 · ' + fmt.int(lost) + ' 个亏' + (even > 0 ? ' · ' + fmt.int(even) + ' 个持平' : '')),
          ui.stat('赚钱的地址共赚', fmt.compact(gain), won.length ? '人均赚 ' + fmt.compact(gain / won.length) : '暂无', 'gain'),
          ui.stat('估算手续费', fmt.compact(main.markets.reduce(function (a, m) { return a + m.fees; }, 0)), '只收吃单的')));
      }
      if (byVol && rows.length) {
        var top10 = rows.filter(function (r) { return r.vrank <= 10; }).reduce(function (a, r) { return a + r.volume; }, 0);
        var apiVol = rows.filter(function (r) { return r.wk === 'eoa'; }).reduce(function (a, r) { return a + r.volume; }, 0);
        el.appendChild(h('div.stats', volStats,
          ui.stat('地址', fmt.int(rows.length)),
          ui.stat('前 10 名占', ui.share(top10, sideTotal), '前 10 名的成交额 / 所有地址成交额之和(买卖两边都算)'),
          ui.stat('API 用户 (私钥钱包) 占', ui.share(apiVol, sideTotal), fmt.int(rows.filter(function (r) { return r.wk === 'eoa'; }).length) + ' 个地址 · 只算查出是私钥钱包的')));
      }
      var filter = ctx.params.f || '';
      var multi = ctx.params.mm === '1';
      // 只列出所选日期有轮次/成交(或当前选中)的市场, 按顶栏分组整理, 避免 110 个市场平铺一长串
      var metaMap = Object.create(null);
      (PB.meta.markets || []).forEach(function (m) { metaMap[m.key] = m; });
      var activeMks = main.markets.filter(function (m) { return m.addresses > 0 || m.rounds > 0 || m.market === filter; });
      var mkGroups = Object.create(null), mkGroupOrder = [];
      (activeMks.length ? activeMks : main.markets).forEach(function (m) {
        var g = (metaMap[m.market] && metaMap[m.market].group) || '其他';
        if (!mkGroups[g]) { mkGroups[g] = []; mkGroupOrder.push(g); }
        mkGroups[g].push(m);
      });
      var sel = h('select', { 'aria-label': '按市场筛选' }, h('option', { value: '' }, '所有市场'), mkGroupOrder.map(function (g) {
        return h('optgroup', { label: g }, mkGroups[g].map(function (m) {
          return h('option', { value: m.market, selected: m.market === filter }, '玩过 ' + m.label);
        }));
      }));
      var multiBox = h('label.check', h('input', { type: 'checkbox', checked: multi }), '只看玩了 2 个市场以上的');
      var search = h('input.search', { type: 'search', placeholder: '在下面的榜里筛: 地址 / 备注名 / 昵称', value: ctx.params.q || '' });
      var wkBox = h('select', { title: '钱包类型(链上查的): 私钥钱包高概率为 API / 程序下单' }, [['', '全部钱包'], ['api', 'API 用户']].map(function (o) {
        return h('option', { value: o[0], selected: o[0] === (ctx.params.wk || '') }, o[1]);
      }));
      var box = h('div');
      var filterStat = h('span.filter-stat.muted');
      var resetBtn = h('button.small', { type: 'button', onclick: function () {
        search.value = sel.value = wkBox.value = '';
        multiBox.firstChild.checked = false;
        apply();
      } }, '重置筛选');
      // 一行的名次: 按成交额时用成交额名次
      function rk(r) { return byVol ? r.vrank : r.rank; }
      // 他玩的市场, 最大的在前; 正在筛某个市场的, 那个放第一
      function marketsOf(r) {
        var ms = byVol ? r.markets.slice().sort(function (a, b) { return b[2] - a[2]; }) : r.markets, one = sel.value;
        return one ? ms.filter(function (m) { return m[0] === one; }).concat(ms.filter(function (m) { return m[0] !== one; })) : ms;
      }
      var marketCol = { label: '市场', key: 'mk', num: true, get: function (r) { return r.markets.length; }, cell: function (r) {
        return h('div.chips', marketsOf(r).slice(0, 3).map(function (m) {
          return byVol ? h('span.chip', ui.marketLabel(m[0]) + ' ', h('b', fmt.compact(m[2])))
            : h('span.chip', ui.marketLabel(m[0]) + ' ', h('b.' + PB.tone(m[1]), fmt.signed(m[1], 0)));
        }), r.markets.length > 3 ? h('span.chip.more', '+' + (r.markets.length - 3)) : null);
      }, cls: 'hide-s', tip: byVol ? '成交额最大的几个市场' : '盈亏最大的几个市场' };
      function apply() {
        PB.setParams({ f: sel.value, mm: multiBox.firstChild.checked ? '1' : '', q: search.value.trim(), wk: wkBox.value });
        var text = search.value.trim().toLowerCase();
        var list = rows.filter(function (r) {
          if (sel.value && !r.markets.some(function (m) { return m[0] === sel.value; })) return false;
          if (multiBox.firstChild.checked && r.markets.length < 2) return false;
          if (wkBox.value === 'api' && r.wk !== 'eoa') return false;
          if (text) {
            var nm = ((PB.remarks[r.wallet] || '') + ' ' + (r.name || '')).toLowerCase();
            if (r.wallet.indexOf(text) < 0 && nm.indexOf(text) < 0) return false;
          }
          return true;
        });
        var active = list.length < rows.length || !!(text || sel.value || wkBox.value || multiBox.firstChild.checked);
        filterStat.textContent = '筛出 ' + fmt.int(list.length) + ' / ' + fmt.int(rows.length) + ' 个地址';
        filterStat.hidden = resetBtn.hidden = !active;
        box.innerHTML = '';
        var nothing = rows.length ? '没有符合条件的地址' : ui.otherDays(ctx, '这段日期还没有统计好的轮次');
        var rankCol = { label: '名次', key: 'rank', num: true, up: true, get: rk, cell: function (r) { return String(rk(r)); }, cls: 'rank hide-s' };
        var whoCol = { label: '地址', key: 'who', cell: function (r) {
          var ms = marketsOf(r);
          var subTxt = ms.slice(0, 2).map(function (m) {
            return ui.marketLabel(m[0]) + ' ' + (byVol ? fmt.compact(m[2]) : fmt.signed(m[1], 0));
          }).join(' · ') + (ms.length > 2 ? ' · +' + (ms.length - 2) : '');
          return h('div',
            // 地址页只看一个市场: 去它最大的那个, 不然打开的可能是它没玩过的市场
            h('span.nw', h('span.show-s.muted', '#' + rk(r) + ' '), ui.who(r.wallet, r.name, { market: ms.length ? ms[0][0] : null })),
            subTxt ? h('div.show-s.rsub', subTxt) : null);
        } };
        var preCol = { label: '盘前成交', key: 'pre', num: true, get: function (r) { return r.pre_volume; }, cell: function (r) { return ui.preCell(r.pre_volume, r.volume); }, cls: 'hide-m',
          tip: ui.preTip + '(这个地址: 挂单 + 吃单)' };
        if (byVol) {
          box.appendChild(ui.table([
            rankCol, whoCol,
            { label: '成交额', key: 'vol', num: true, get: function (r) { return r.volume; }, cell: function (r) { return h('b', fmt.money(r.volume, 0)); } },
            { label: '占全部', key: 'share', num: true, get: function (r) { return r.volume; }, cell: function (r) { return ui.share(r.volume, sideTotal); }, cls: 'hide-s',
              tip: '它的成交额 / 所有地址成交额之和(地址的成交额买卖两边都算: 挂单 + 吃单; 所有地址加起来正好 100%)' },
            { label: '挂单占比', key: 'maker', num: true, get: function (r) { return r.maker / Math.max(1e-9, r.volume); }, cell: function (r) { return fmt.pct(r.maker, r.volume); }, cls: 'hide-s',
              tip: '挂单(maker)成交额占它成交额的比例; 剩下的是吃单' },
            preCol,
            { label: '盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
            { label: '轮数', key: 'rounds', num: true, get: function (r) { return r.rounds; }, cell: function (r) { return String(r.rounds); }, cls: 'hide-m' },
            marketCol
          ], list, { id: 'vol', limit: 150, sortKey: 'vol', rowClick: function (r) { openOne(r.wallet); }, rowHref: oneHref, empty: nothing }));
          return;
        }
        box.appendChild(ui.table([
          rankCol, whoCol,
          { label: '总盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
          { label: '成交额', key: 'vol', num: true, get: function (r) { return r.volume; }, cell: function (r) { return fmt.money(r.volume, 0); }, cls: 'hide-s' },
          preCol,
          { label: '轮数', key: 'rounds', num: true, get: function (r) { return r.rounds; }, cell: function (r) { return String(r.rounds); }, cls: 'hide-s' },
          { label: '胜率', key: 'win', num: true, get: function (r) { return r.wins / Math.max(1, r.rounds); }, cell: function (r) { return fmt.pct(r.wins, r.rounds); }, cls: 'hide-m' },
          marketCol
        ], list, { id: 'main', limit: 150, sortKey: 'pnl', rowClick: function (r) { openOne(r.wallet); }, rowHref: oneHref, empty: nothing }));
      }
      [sel, multiBox.firstChild, wkBox].forEach(function (x) { x.addEventListener('change', apply); });
      var t = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(t); });
      search.addEventListener('input', function () { clearTimeout(t); t = setTimeout(function () { if (!el.isConnected) return; apply(); }, 200); });
      var mkCard = marketsCard(ctx, main, rows);
      mkCard.id = 'all-markets';
      var toMarkets = ['all-markets', '各个市场的成交额'], toAddrs = ['all-addrs', (byVol ? '成交额排名 (' : '地址榜 (') + fmt.int(main.addresses) + ')'];
      if (rows.length) el.appendChild(ui.jumpbar(byVol ? [toMarkets, toAddrs] : [toAddrs, toMarkets]));
      if (byVol) el.appendChild(mkCard);
      var bySeg = ui.seg([['pnl', '按盈亏'], ['vol', '按成交额']], byVol ? 'vol' : 'pnl', function (v) { PB.setParams({ by: v === 'vol' ? 'vol' : '' }, true, true); });
      var addrCard = ui.card((byVol ? '成交额排名 (' : '地址榜 (') + fmt.int(main.addresses) + ' 个地址)', h('div', h('div.toolbar', search, sel, wkBox, multiBox, filterStat, resetBtn), box), bySeg);
      addrCard.id = 'all-addrs';
      el.appendChild(addrCard);
      apply();
      // 各个市场(按成交额时放在地址榜前面)
      if (!byVol) el.appendChild(mkCard);
    }
  };

  // 各个市场的成交额排名; 也可以按大类(加密货币 / 商品 / 股指 / 个股 / 外汇)、按品种(BTC / 黄金 / NVDA …)、按周期(5 分钟 / 15 分钟 …)合起来看
  function marketsCard(ctx, main, rows) {
    var mode = ctx.params.mg || '';
    var meta = {};
    (PB.meta.markets || []).forEach(function (m) { meta[m.key] = m; });
    var asset = function (key) { return (meta[key] && meta[key].asset) || key.split('-')[0].toUpperCase(); };
    var period = function (key) { var m = meta[key]; return m ? m.label.replace(m.asset + ' ', '') : key; };
    var periodSecs = function (key) { return (meta[key] && meta[key].secs) || 0; };
    var kind = function (key) { return (meta[key] && meta[key].kind) || '加密货币'; };
    var traded = main.markets.filter(function (m) { return m.addresses > 0 || m.rounds > 0; });
    var idle = main.markets.filter(function (m) { return !(m.addresses > 0 || m.rounds > 0); });
    var total = traded.reduce(function (a, m) { return a + m.volume; }, 0);
    var totalPre = traded.reduce(function (a, m) { return a + (m.pre_volume || 0); }, 0);
    // 每个市场(或每一组)成交最多的地址、去重后的地址数: 用地址榜每一行里各市场的成交额算
    function groupOf(key) { return mode === 'asset' ? asset(key) : mode === 'tf' ? period(key) : mode === 'kind' ? kind(key) : key; }
    var groups = {}, order = [];
    traded.forEach(function (m) {
      var g = groupOf(m.market);
      if (!groups[g]) { groups[g] = { key: g, label: mode ? g : m.label, market: mode ? '' : m.market, secs: periodSecs(m.market), volume: 0, pre: 0, fees: 0, rounds: 0, fetched: 0, resolved: 0, markets: 0, addrs: 0, best: null }; order.push(g); }
      var x = groups[g];
      x.volume += m.volume; x.pre += m.pre_volume || 0; x.fees += m.fees; x.rounds += m.rounds; x.fetched += m.fetched; x.resolved += m.resolved; x.markets++;
      if (!mode) x.addrs = m.addresses;
    });
    rows.forEach(function (r) {
      var per = {}, top = {};   // top: 它在这一组里成交最多的那个市场(链接去这个市场的地址页)
      r.markets.forEach(function (m) {
        var g = groupOf(m[0]);
        if (!groups[g]) return;
        per[g] = (per[g] || 0) + m[2];
        if (!top[g] || m[2] > top[g][2]) top[g] = m;
      });
      Object.keys(per).forEach(function (g) {
        var x = groups[g];
        if (mode) x.addrs++;
        if (!x.best || per[g] > x.best.v) x.best = { w: r.wallet, n: r.name, v: per[g], m: top[g][0] };
      });
    });
    var list = order.map(function (g) { return groups[g]; });
    list.slice().sort(function (a, b) { return b.volume - a.volume; }).forEach(function (x, i) { x.rank = i + 1; });
    var head = mode === 'asset' ? '品种' : mode === 'tf' ? '周期' : mode === 'kind' ? '大类' : '市场';
    var tbl = ui.table([
      { label: '名次', key: 'rank', num: true, up: true, get: function (x) { return x.rank; }, cell: function (x) { return String(x.rank); }, cls: 'rank' },
      { label: head, key: 'm', get: mode === 'tf' ? function (x) { return x.secs; } : function (x) { return x.label; }, num: false, cell: function (x) {
        return x.market ? h('a', { href: PB.link('board', '', { market: x.market, params: { s: 'vol' } }), title: '看这个市场谁成交最多' }, x.label) : h('span', x.label, h('small.muted', ' ' + x.markets + ' 个市场'));
      } },
      { label: '成交额', key: 'v', num: true, get: function (x) { return x.volume; }, cell: function (x) { return h('b', fmt.money(x.volume, 0)); } },
      { label: '占比', key: 's', num: true, get: function (x) { return x.volume; }, cell: function (x) {
        var pct = total ? x.volume * 100 / total : 0;
        // 小市场(ZEC、HYPE 日涨跌、外汇这种)占比不到 1%, 用 ui.share 写 0.3% / <0.1%, 不写成 0%
        return h('span.nw', ui.share(x.volume, total), h('span.sharebar.hide-s', x.volume > 0 ? h('i', { style: { width: Math.round(pct) + '%' } }) : null));
      }, tip: '占全部市场成交额的比例' },
      { label: '盘前成交', key: 'pre', num: true, get: function (x) { return x.pre; }, cell: function (x) { return ui.preCell(x.pre, x.volume); }, cls: 'hide-s',
        tip: ui.preTip + '(和成交额一样按吃单那一边算)' },
      { label: '地址', key: 'n', num: true, get: function (x) { return x.addrs; }, cell: function (x) { return fmt.int(x.addrs); }, cls: 'hide-s', tip: mode ? '这几个市场里有成交的地址(同一个地址只算一次)' : null },
      { label: '平均每轮', key: 'a', num: true, get: function (x) { return x.fetched ? x.volume / x.fetched : null; }, cell: function (x) { return x.fetched ? fmt.money(x.volume / x.fetched, 0) : '–'; }, cls: 'hide-m', tip: '成交额 / 已统计的轮数' },
      { label: '成交最多的地址', key: 'b', get: function (x) { return x.best ? x.best.v : null; }, cell: function (x) {
        return x.best ? h('div.duo', ui.who(x.best.w, x.best.n, { market: x.best.m }), h('span.num.muted', fmt.compact(x.best.v))) : h('span.muted', '–');
      }, cls: 'hide-s' },
      { label: '估算手续费', key: 'f', num: true, get: function (x) { return x.fees; }, cell: function (x) { return fmt.money(x.fees, 0); }, cls: 'hide-m' },
      { label: '轮次', key: 'r', num: true, get: function (x) { return x.rounds; }, cell: function (x) {
        return x.fetched < x.resolved ? h('span', x.fetched + ' / ' + x.resolved + ' ', h('small.muted', '(还差 ' + (x.resolved - x.fetched) + ')')) : (x.fetched + ' / ' + x.rounds);
      }, tip: '已统计 / 已结算(或全部)', cls: 'hide-s' }
    ], list, { id: 'mk-' + (mode || 'm'), sortKey: 'v', limit: 50, empty: '还没有数据' });
    var seg = ui.seg([['', '按市场'], ['kind', '按大类'], ['asset', '按品种'], ['tf', '按周期']], mode, function (v) { PB.setParams({ mg: v }, true, true); });
    var idleNode = null;
    if (idle.length) {
      var idleNames = idle.map(function (m) { return m.label; }).join('、');
      idleNode = idle.length > 10
        ? h('details.fold', h('summary', '所选日期没有轮次的市场：共 ' + idle.length + ' 个（点击展开）'), h('p.muted', idleNames))
        : h('p.muted', '所选日期没有轮次的: ' + idleNames);
    }
    return ui.card('各个市场的成交额 (共 ' + fmt.compact(total) + ' USDC · 盘前 ' + fmt.compact(totalPre) + ')', h('div', tbl,
      h('p.muted', '成交额按吃单那一边算(每笔成交只算一次), 只算已经结算、统计好的轮次; 盘前成交是其中开盘前成交的部分(小字是占这个市场成交额的比例); 点市场名看这个市场的成交额排名。'),
      idleNode), seg);
  }

  function oneAddress(ctx, one, byVol) {
    var me = one.me;
    var partial = one.markets.some(function (m) { return m.fetched < m.resolved || (m.total_days && m.listed_days < m.total_days); });
    if (!me) return ui.card(fmt.addr(one.address), ui.empty('这个地址在所选日期没有统计到成交' + (partial ? '(还有市场没统计完, 见上面)' : '')));
    // 地址页只看一个市场: 去它最大的那个(按盈亏看的是盈亏最大的, 按成交额看的是成交最多的)
    var main = me.markets.slice().sort(function (a, b) { return byVol ? b[2] - a[2] : Math.abs(b[1]) - Math.abs(a[1]); })[0];
    var where = main ? { market: main[0] } : {};
    var head = h('div.addrhead', ui.who(one.address, me.name, where), h('span.muted', byVol ? ' 成交额第 ' + fmt.int(me.vrank) + ' / ' + fmt.int(one.addresses) + ' · 盈亏第 ' + fmt.int(me.rank) : ' 总排名 第 ' + fmt.int(me.rank) + ' / ' + fmt.int(one.addresses)));
    var stats = h('div.stats',
      ui.stat('总盈亏', ui.money(me.pnl), null, 'big'),
      ui.stat('成交额', fmt.money(me.volume, 0), '盘前 ' + fmt.money(me.pre_volume, 0) + ' (' + ui.prePct(me.pre_volume, me.volume) + ')'),
      ui.stat('轮数', String(me.rounds), '胜率 ' + fmt.pct(me.wins, me.rounds)),
      ui.stat('估算手续费', fmt.money(me.fee)),
      ui.stat('市场', String(me.markets.length)));
    var tbl = ui.table([
      { label: '市场', key: 'm', cell: function (m) { return h('a', { href: PB.link('address', one.address, { market: m[0] }) }, ui.marketLabel(m[0])); } },
      { label: '盈亏', key: 'p', num: true, get: function (m) { return m[1]; }, cell: function (m) { return ui.money(m[1]); } },
      { label: '成交额', key: 'v', num: true, get: function (m) { return m[2]; }, cell: function (m) { return fmt.money(m[2], 0); } },
      { label: '盘前成交', key: 'pre', num: true, get: function (m) { return m[4]; }, cell: function (m) { return ui.preCell(m[4], m[2]); }, cls: 'hide-s', tip: ui.preTip },
      { label: '轮数', key: 'n', num: true, get: function (m) { return m[3]; }, cell: function (m) { return String(m[3]); } }
    ], me.markets, { id: 'one-mk' });
    var daily = (one.daily || []).slice().reverse();
    var chart = daily.length > 1 ? charts.bars(daily.map(function (d) {
      return {
        label: d.day, short: d.day.slice(5), value: d.volume,
        tip: [PB.dates.label(d.day), '成交额 ' + fmt.money(d.volume, 0) + ' · 盘前 ' + fmt.money(d.pre_volume, 0), '盈亏 ' + fmt.signed(d.pnl)].concat(d.markets.slice(0, 5).map(function (m) { return ui.marketLabel(m[0]) + ' ' + fmt.money(m[1], 0); }))
      };
    }), { kind: 'vol', height: 160 }) : null;
    return ui.card(null, h('div', head, stats, h('div.cols', h('div', h('h4', '各市场盈亏'), tbl),
      h('div', h('h4', '每天的成交额 (所有市场)'), chart || h('p.muted', ctx.days > 1 ? '' : '只看一天; 选近 7 天、近 30 天可以看每天的成交额'))),
      h('p', h('a.button', { href: PB.link('address', one.address, where) }, '打开地址页' + (main ? ' (' + ui.marketLabel(main[0]) + ')' : '')))));
  }

  // 地址页"交易类型"卡片: 结论、特征标签、解释、对上的关键几条; 全部依据和"十类是怎么分的"收着
  function styleCard(st) {
    var tick = function (c) { return c.pass ? h('span.gain', '✓') : h('span.muted', '✗'); };
    var key = st.checks.filter(function (c) { return c.decisive; });
    var head = h('div.stylehead',
      h('span.kind.big.k-' + st.kind + (st.level === 'weak' ? '.weak' : ''), st.name),
      h('span.muted', st.level_text),
      st.tags.map(function (t) { return h('span.chip', { title: t.tip }, t.name); }));
    var body = h('div', head, h('p', st.meaning));
    if (key.length) {
      body.appendChild(h('ul.keychecks', key.map(function (c) {
        return h('li', tick(c), ' ', c.label, ': ', h('b', c.value), h('span.muted', '(' + c.rule + ')'), c.near ? h('span.tag.wait', '接近门槛') : null);
      })));
    } else {
      body.appendChild(h('p.muted', '前面九类的条件都对不上(见下面的判断依据)。'));
    }
    if (st.also.length) {
      body.appendChild(h('p.also', '也可能是: ', st.also.map(function (a, i) {
        return h('span', i ? '; ' : '', h('b', a.name), '(' + a.because.join('、') + ' 离门槛很近)');
      })));
    }
    function fold(id, title, content) {
      var open = PB.store.get(id, false);
      var det = h('details.fold', { open: open }, h('summary', title), content);
      det.addEventListener('toggle', function () { PB.store.set(id, det.open); });
      return det;
    }
    body.appendChild(fold('styleChecks', '查看全部 ' + st.checks.length + ' 项判断依据', ui.table([
      { label: '看什么', key: 'l', cell: function (c) { return c.decisive ? h('b', c.label) : c.label; } },
      { label: '它的数', key: 'v', cell: function (c) { return h('span.nw', c.value); } },
      { label: '怎么算', key: 'r', cls: 'hide-s', cell: function (c) { return h('span.muted', c.rule); } },
      { label: '对上', key: 'p', cell: function (c) { return h('span.nw', tick(c), c.near ? h('span.tag.wait', '接近门槛') : null); } }
    ], st.checks, { id: 'style-checks', limit: 20 })));
    body.appendChild(fold('styleRules', '十类是怎么分的(从上往下, 第一条对上的就是)', ui.table([
      { label: '类型', key: 'k', cell: function (k) { return h('span.nw', ui.kindTag(k.kind), k.kind === st.kind ? h('span.tag.cur', '它') : null); } },
      { label: '怎么分', key: 'r', cell: function (k) { return k.rule; } },
      { label: '是什么意思', key: 'm', cls: 'hide-s', cell: function (k) { return h('span.muted', k.meaning); } }
    ], ui.styles(), { id: 'style-rules', limit: 20 })));
    body.appendChild(h('p.muted', '按这个地址在所选日期、这个市场里的成交推断, 不是平台给的身份; 和排行榜的"类型"列是同一套算法、同样的数。轮数多、看多天的更准。'));
    var card = ui.card('交易类型', body);
    card.id = 'stylecard';
    return card;
  }

  // ---------- 地址 ----------
  var lvMemo = null;   // 地址页"买入时间 / 成交价位"最近一次的结果: {key, page, at, data}
  views.address = {
    title: '地址',
    load: function (ctx) {
      if (!ctx.arg) return Promise.resolve(null);
      // 找不到也照样画页面(留着查找框), 不整页换成一行报错; 网络断了、服务器忙的照常报错, 由 app.js 留着旧内容再试
      return PB.api('/api/address?' + PB.qs({ wallet: ctx.arg, market: ctx.market, end: ctx.end, days: ctx.days }), { signal: ctx.signal }).catch(function (e) {
        if (!PB.badAsk(e)) throw e;
        return { error: e.message };
      });
    },
    render: function (ctx, d, el) {
      el.appendChild(ui.lookupForm('address', ctx.arg, '查看'));
      if (!d) {
        var quick = ui.quickWallets('address');
        if (quick) el.appendChild(quick);
        el.appendChild(ui.empty('填一个地址(或直接粘贴 Polymarket 主页链接)看它怎么交易的; 也可以在排行榜上点一行。'));
        return;
      }
      if (d.error) { el.appendChild(ui.lookupError(ctx.arg, d.error, function (w) { return PB.link('address', w); })); return; }
      if (d.wallet !== ctx.arg) { PB.replaceArg(d.wallet); }
      if (PB.rememberWallet) PB.rememberWallet(d.wallet, d.name);
      // 快捷切换条: 在最近查看 / 观察地址间一键对照, 不必退回排行榜
      var quickItems = [], quickSeen = Object.create(null);
      quickSeen[d.wallet] = true;
      (PB.recentWallets ? PB.recentWallets() : []).forEach(function (x) {
        if (!x || !x.wallet || quickSeen[x.wallet]) return;
        quickSeen[x.wallet] = true;
        quickItems.push({ w: x.wallet, n: x.name || '' });
      });
      Object.keys(PB.watched || {}).forEach(function (w) {
        if (quickSeen[w] || quickItems.length >= 12) return;
        quickSeen[w] = true;
        quickItems.push({ w: w, n: '' });
      });
      if (quickItems.length) {
        el.appendChild(h('div.quickbar',
          h('span.muted', '快切:'),
          quickItems.slice(0, 10).map(function (x) {
            var nm = ui.displayName(x.w, x.n) || fmt.addr(x.w);
            return h('a.quickpill', { href: PB.link('address', x.w), 'data-w': x.w },
              PB.watched[x.w] ? h('span.star', '★') : null, nm);
          })));
      }
      var t = d.total;
      var label = d.remark || d.name;
      var watchBtn = h('button', { type: 'button', onclick: function () {
        if (watchBtn.disabled) return;
        watchBtn.disabled = true;   // 请求回来之前别让连点再发一次
        function changed() { PB.toast((d.watched ? '已取消观察: ' : '已加入观察列表: ') + ui.callName(d.wallet, d.name)); return PB.reloadLists().then(PB.refresh); }
        (d.watched ? ui.unwatch(d.wallet, d.name, changed) : PB.api('/api/watch', { method: 'POST', body: { wallet: d.wallet } }).then(changed))
          .catch(function (err) { PB.toast(err.message, true); })
          .then(function () { watchBtn.disabled = false; });
      } }, d.watched ? '★ 取消观察' : '☆ 观察');
      var remarkBtn = h('button', { type: 'button', onclick: function () {
        ui.editModal({
          title: '编辑备注名',
          label: '给 ' + fmt.addr(d.wallet) + ' 起个备注名 (留空即删除)',
          value: d.remark || '',
          placeholder: '输入备注名…',
          maxLen: 40,
          onSave: function (v) {
            return PB.api('/api/remark', { method: 'POST', body: { wallet: d.wallet, name: v.trim() } })
              .then(function () { PB.toast('备注名已保存'); return PB.reloadLists(); })
              .then(PB.refresh);
          }
        });
      } }, '备注…');
      var copyCode = ui.makeKeyClickable(h('code.copy', { title: '点一下复制完整地址' }, h('span.copy-txt', d.wallet)), function () {
        PB.copyTell(d.wallet, '地址已复制');
      });
      var styleBadge = d.style ? ui.makeKeyClickable(h('span.clickable', ui.kindTag(d.style.kind, d.style.level), h('small.muted', ' ' + d.style.level_text)), function () {
        PB.jumpTo('stylecard');
      }) : '–';
      el.appendChild(h('div.pagehead',
        h('h2', label || fmt.addr(d.wallet), d.remark && d.name ? h('small.muted', ' (' + d.name + ')') : null),
        h('div.pagesub.meta-row',
          copyCode,
          ui.profileLink(d.wallet),
          d.rpc ? ui.walletTag(d.wallet_kind) : null),
        h('div.headbtns', watchBtn, remarkBtn, h('a.button', { href: PB.link('versus', d.wallet) }, '对手方'))));
      el.appendChild(ui.progress(d.progress, ui.marketLabel(ctx.market)));
      // 快速跳转锚点条: 长页一键直达「买入时间 / 成交价位 / 每一轮」
      if (t.rounds || d.markets.length) {
        var bar = ui.jumpbar([
          d.style ? ['stylecard', '交易类型'] : null,
          d.markets.length ? ['addr-markets', '各市场 (' + d.markets.length + ')'] : null,
          t.rounds ? ['addr-curves', '走势'] : null,
          t.rounds ? ['addr-timing', '买入时间'] : null,
          t.rounds ? ['addr-levels', '成交价位'] : null,
          t.rounds ? ['addr-rounds', '每一轮 (' + fmt.int(d.rounds.length) + ')'] : null
        ].filter(Boolean));
        if (bar) el.appendChild(bar);
      }
      // 多市场全貌提示 + 高挂单占比返佣提醒(避免仅看默认市场误判或误解做市商账面亏损)
      var allMktPnl = d.markets.reduce(function (a, m) { return a + m.pnl; }, 0);
      var bestMkt = d.markets.reduce(function (best, m) { return !best || m.pnl > best.pnl ? m : best; }, null);
      var unfinished = ui.unfinished(d.progress);
      var noTrades = unfinished ? '还没统计到它的成交' : '这个市场没有成交';
      var pnlSub = [d.rank ? '第 ' + fmt.int(d.rank) + ' / ' + fmt.int(d.of) + ' 名' : (t.rounds ? '' : noTrades)];
      if (t.volume > 0 && t.maker / t.volume >= 0.6) {
        pnlSub.push((pnlSub[0] ? ' · ' : '') + '不含挂单返佣');
      }
      if (d.markets.length > 1) {
        pnlSub.push(h('br'));
        pnlSub.push('全 ' + d.markets.length + ' 市场 ' + fmt.signed(allMktPnl, 0));
        if (bestMkt && bestMkt.market !== ctx.market && bestMkt.pnl > Math.max(0, t.pnl)) {
          pnlSub.push(' · 主盈利 ');
          pnlSub.push(h('a', { href: PB.link('address', d.wallet, { market: bestMkt.market }), title: '切换到 ' + bestMkt.label + ' (' + fmt.signed(bestMkt.pnl) + ')' }, bestMkt.label));
        }
      }
      // 先从每一轮的首笔时间算一个即时占位(逐笔加权平均买入点随下面 /api/versus 返回后无缝替换为精确值)
      var buyFirstDts = d.rounds
        .filter(function (r) { return (r.up_buy[0] + r.down_buy[0]) > 0 && r.first_ts; })
        .map(function (r) { return r.first_ts - r.start_ts; })
        .sort(function (a, b) { return a - b; });
      var initFirstMed = buyFirstDts.length ? buyFirstDts[Math.floor(buyFirstDts.length / 2)] : null;
      var buyStatVal = h('span', initFirstMed != null ? fmt.rel(initFirstMed) : '–');
      var buyStatSub = h('span', initFirstMed != null ? '首笔入场中位 · 正在算逐笔均点…' : (t.rounds ? '所选日期无买入' : noTrades));
      var buyStatCard = h('div.stat',
        h('div.statlabel', '平均买入时间'),
        h('div.statvalue', buyStatVal),
        h('div.statsub', buyStatSub));
      el.appendChild(h('div.stats',
        ui.stat(ui.marketLabel(ctx.market) + ' 盈亏', ui.money(t.pnl), pnlSub, 'big'),
        ui.stat('成交额', fmt.money(t.volume, 0), ['挂单 ' + fmt.pct(t.maker, t.volume) + ' · 吃单 ' + fmt.pct(t.taker, t.volume), h('br'),
          h('span', { title: ui.preTip }, '盘前 ' + fmt.money(t.pre_volume, 0) + ' (' + ui.prePct(t.pre_volume, t.volume) + ')')]),
        ui.stat('轮数', fmt.int(t.rounds), '赚 ' + fmt.int(t.wins) + ' 轮 · 胜率 ' + fmt.pct(t.wins, t.rounds)),
        buyStatCard,
        ui.stat('估算手续费', fmt.money(t.fee), t.volume ? '占成交额 ' + (t.fee * 100 / t.volume).toFixed(2) + '%' : '只收吃单的'),
        ui.stat('交易类型', styleBadge,
          t.rounds ? '两边都买 ' + t.both + ' 轮 · 只买 Up ' + t.up_only + ' · 只买 Down ' + t.down_only : null)));
      if (d.style) el.appendChild(styleCard(d.style));
      // 各市场
      if (d.markets.length) {
        var mkCard = ui.card('各市场盈亏', ui.table([
          { label: '市场', key: 'm', cell: function (m) {
            return m.market === ctx.market ? h('span', m.label + ' ', h('span.tag.cur', '正在看')) : h('a', { href: PB.link('address', d.wallet, { market: m.market }) }, m.label);
          } },
          { label: '盈亏', key: 'p', num: true, get: function (m) { return m.pnl; }, cell: function (m) { return ui.money(m.pnl); } },
          { label: '成交额', key: 'v', num: true, get: function (m) { return m.volume; }, cell: function (m) { return fmt.money(m.volume, 0); } },
          { label: '盘前成交', key: 'pre', num: true, get: function (m) { return m.pre_volume; }, cell: function (m) { return ui.preCell(m.pre_volume, m.volume); }, cls: 'hide-s', tip: ui.preTip },
          { label: '轮数', key: 'n', num: true, get: function (m) { return m.rounds; }, cell: function (m) { return String(m.rounds); } },
          { label: '胜率', key: 'w', num: true, get: function (m) { return m.wins / Math.max(1, m.rounds); }, cell: function (m) { return fmt.pct(m.wins, m.rounds); }, cls: 'hide-s' }
        ], d.markets, { id: 'markets' }), h('span.muted', d.markets.length + ' 个市场合计 ', ui.money(allMktPnl)));
        mkCard.id = 'addr-markets';
        el.appendChild(mkCard);
      }
      // 以前的日子只补看过的市场: 这里可能不全, 说清楚, 给个补全的办法
      var gapsText = ui.gapsText(d.gaps);
      if (gapsText) {
        el.appendChild(h('p.muted', gapsText + ', 上面的各市场盈亏可能不全。', PB.meta.offline ? '离线模式不会补。'
          : ['打开', h('a', { href: PB.link('all', '', { params: { a: d.wallet } }) }, '全部市场'), '页看这段日期, 后台会把每个市场都补上。']));
      }
      var early = ui.tooOld(ctx.d1);
      if (early) el.appendChild(h('p.muted', early + ', 上面的各市场盈亏只算缓存里有的。'));
      if (!t.rounds) {
        el.appendChild(ui.card(null, ui.otherDays(ctx, unfinished ? '还没统计到它在这个市场、这段日期的成交'
          : (noRounds(ctx.market, d.progress) || '它在这个市场、这段日期没有成交') + (d.markets.length ? '; 别的市场的在上面, 点市场名切过去' : ''))));
        return;
      }
      // 累计盈亏 + 风控指标(最大回撤 / 盈亏比 / 连赢连亏 / 买入收益率)
      var rounds = d.rounds.slice().reverse();
      var cum = 0, peak = 0, maxDD = 0, winSum = 0, winN = 0, lossSum = 0, lossN = 0;
      var curW = 0, maxW = 0, curL = 0, maxL = 0, buyUsdTotal = 0;
      var pts = rounds.map(function (r) {
        cum += r.pnl;
        if (cum > peak) peak = cum;
        var dd = peak - cum;
        if (dd > maxDD) maxDD = dd;
        buyUsdTotal += (r.up_buy[1] || 0) + (r.down_buy[1] || 0);
        if (r.pnl > 0) {
          winSum += r.pnl; winN++; curW++; curL = 0; if (curW > maxW) maxW = curW;
        } else if (r.pnl < 0) {
          lossSum += -r.pnl; lossN++; curL++; curW = 0; if (curL > maxL) maxL = curL;
        }
        return {
          x: r.start_ts,
          y: cum,
          tip: [fmt.time(r.start_ts, true) + ' 那一轮', '这一轮 ' + fmt.signed(r.pnl), '累计 ' + fmt.signed(cum), '点击查看该轮复盘'],
          onclick: function () { PB.go('round', r.slug, { a: d.wallet }); }
        };
      });
      pts.unshift({ x: rounds[0].start_ts - 1, y: 0, tip: ['开始', '0'] });
      var avgWin = winN ? winSum / winN : 0;
      var avgLoss = lossN ? lossSum / lossN : 0;
      var plRatio = avgLoss > 0 ? (avgWin / avgLoss) : null;
      var riskItems = [
        h('span', { title: '从历史累计盈亏高点到后续低点的最大回落幅度' }, '最大回撤 ', h('b' + (maxDD > 0.01 ? '.loss' : ''), maxDD > 0.01 ? '-' + fmt.money(maxDD) : '0')),
        h('span', { title: '赚钱轮平均赚多少 / 亏钱轮平均亏多少' }, '均盈 / 均亏 ', h('b.gain', winN ? '+' + fmt.money(avgWin) : '–'), ' / ', h('b.loss', lossN ? '-' + fmt.money(avgLoss) : '–'), plRatio != null ? ' (比 ' + plRatio.toFixed(2) + ')' : ''),
        h('span', '最长连赢 / 连亏 ', h('b', maxW + ' / ' + maxL + ' 轮')),
        buyUsdTotal > 0 ? h('span', { title: '净盈亏 / 总买入花费(含手续费)' }, '买入收益率 ', h('b.' + PB.tone(t.pnl), (t.pnl >= 0 ? '+' : '') + (t.pnl * 100 / buyUsdTotal).toFixed(1) + '%')) : null
      ].filter(Boolean);
      var unlistedDays = d.progress && d.progress.days ? d.progress.days.filter(function (x) { return !x.listed; }).length : 0;
      var firstTs = rounds[0].start_ts, lastTs = rounds[rounds.length - 1].start_ts;
      var multiDay = ctx.days > 1;
      var cumTicks = firstTs === lastTs
        ? [{ x: firstTs, label: fmt.time(firstTs, multiDay) }]
        : [
            { x: firstTs, label: fmt.time(firstTs, multiDay) },
            { x: Math.round((firstTs + lastTs) / 2), label: fmt.time(Math.round((firstTs + lastTs) / 2), multiDay) },
            { x: lastTs, label: fmt.time(lastTs, multiDay) }
          ];
      var daily = d.daily;
      // 哪几天还没统计完
      var dayUnfinished = Object.create(null);
      ((d.progress && d.progress.days) || []).forEach(function (x) { dayUnfinished[x.day] = !x.listed || x.fetched < x.resolved; });
      var mode = ctx.params.dm || 'pnl';
      var dailyBox = h('div');
      function drawDaily() {
        dailyBox.innerHTML = '';
        if (mode === 'table') {
          dailyBox.appendChild(ui.table([
            { label: '日期', key: 'd', get: function (x) { return x.day; }, cell: function (x) { return PB.dates.label(x.day); } },
            { label: '盈亏', key: 'p', num: true, get: function (x) { return x.pnl; }, cell: function (x) { return x.rounds ? ui.money(x.pnl) : ui.noTrade(dayUnfinished[x.day]); } },
            { label: '成交额', key: 'v', num: true, get: function (x) { return x.volume; }, cell: function (x) { return fmt.money(x.volume, 0); } },
            { label: '盘前成交', key: 'pre', num: true, get: function (x) { return x.pre_volume; }, cell: function (x) { return ui.preCell(x.pre_volume, x.volume); }, cls: 'hide-s', tip: ui.preTip },
            { label: '轮数', key: 'n', num: true, get: function (x) { return x.rounds; }, cell: function (x) { return String(x.rounds); } },
            { label: '胜率', key: 'w', num: true, get: function (x) { return x.wins / Math.max(1, x.rounds); }, cell: function (x) { return fmt.pct(x.wins, x.rounds); } }
          ], daily.slice().reverse(), { id: 'daily', sortKey: 'd' }));
        } else {
          dailyBox.appendChild(charts.bars(daily.map(function (x) {
            return {
              label: x.day, short: x.day.slice(5), value: mode === 'vol' ? x.volume : x.pnl,
              tip: [PB.dates.label(x.day), '盈亏 ' + fmt.signed(x.pnl), '成交额 ' + fmt.money(x.volume, 0) + ' · 盘前 ' + fmt.money(x.pre_volume, 0), x.rounds + ' 轮 · 胜率 ' + fmt.pct(x.wins, x.rounds)],
              onclick: function () { PB.setSpan(x.day, 1); }
            };
          }), { kind: mode === 'vol' ? 'vol' : 'pnl', height: 200, touchTipFirst: true }));
          var active = daily.filter(function (x) { return x.rounds; });
          var vol = daily.reduce(function (a, x) { return a + x.volume; }, 0);
          var preVol = daily.reduce(function (a, x) { return a + (x.pre_volume || 0); }, 0);
          var top = daily.reduce(function (a, x) { return x.volume > (a ? a.volume : -1) ? x : a; }, null);
          dailyBox.appendChild(h('p.muted', ctx.days + ' 天合计成交额 ' + fmt.money(vol, 0) + '(盘前 ' + fmt.money(preVol, 0) + ') · 有成交 ' + active.length + ' 天 · 平均每天 ' + fmt.money(vol / Math.max(1, active.length), 0) + (top ? ' · 最多的是 ' + PB.dates.label(top.day) + '(' + fmt.money(top.volume, 0) + ')' : '')));
        }
      }
      var cols = h('div.cols');
      var cumCard = ui.card('累计盈亏 (按轮 · 点击看单轮)', h('div',
        h('div.riskbar', riskItems),
        charts.line(pts, { height: 200, area: true, xticks: cumTicks, touchTipFirst: true }),
        unlistedDays > 0 ? h('p.muted.small', '注: 所选时段中有 ' + unlistedDays + ' 天尚未列出轮次，平直线段为缺失日期间隙而非休息。') : null));
      cumCard.id = 'addr-curves';
      cols.appendChild(cumCard);
      if (ctx.days > 1) {
        cols.appendChild(ui.card('每天', dailyBox, ui.seg([['pnl', '盈亏'], ['vol', '成交额'], ['table', '每天一行']], mode, function (v) { PB.setParams({ dm: v === 'pnl' ? '' : v }, true, true); })));
        drawDaily();
      }
      el.appendChild(cols);
      // 每小时
      var hours = d.hours;
      el.appendChild(ui.card('按开盘时刻 (' + PB.meta.tz + ') 的盈亏', charts.bars(hours.map(function (x) {
        return { label: x.hour + ' 点', short: String(x.hour), value: x.pnl, dim: !x.rounds, tip: [PB.pad(x.hour) + ':00 – ' + PB.pad(x.hour) + ':59 开盘的轮次', '盈亏 ' + fmt.signed(x.pnl), x.rounds + ' 轮 · 胜率 ' + fmt.pct(x.wins, x.rounds), '成交额 ' + fmt.money(x.volume, 0) + ' · 盘前 ' + fmt.money(x.pre_volume, 0)] };
      }), { height: 170, maxLabels: 24 })));
      // 买入时间分布 + 按成交价位的盈亏(复用同一个 /api/versus 轻量请求, 不增加额外请求)
      var tmBox = h('div', h('p.loading', '加载中 ……'));
      var tmCard = ui.card('买入时间分布 (相对开盘)', tmBox);
      tmCard.id = 'addr-timing';
      el.appendChild(tmCard);
      var lvBox = h('div', h('p.loading', '加载中 ……'));
      var lvCard = ui.card('按成交价位的盈亏', lvBox, h('a.small', { href: PB.link('versus', d.wallet, { params: { v: 'lv' } }) }, '对手方页里看 →'));
      lvCard.id = 'addr-levels';
      el.appendChild(lvCard);
      // 每一轮(支持结果 + 买法 + 时段柱图联动筛选; 手机端自带双行摘要)
      var rf = ctx.params.rf || '';
      var bf = ctx.params.bf || '';
      var bucketFilter = /^[0-5]$/.test(ctx.params.bt || '') ? +ctx.params.bt : null;
      var lastVersus = null;
      var perRoundTiming = null;
      var bucketChipBox = h('span'), roundStat = h('span.filter-stat.muted');
      var roundsBox = h('div');
      function buyDtOf(r) {
        if (perRoundTiming && perRoundTiming[r.slug]) return perRoundTiming[r.slug][1];
        return (r.up_buy[0] + r.down_buy[0]) > 0 && r.first_ts ? (r.first_ts - r.start_ts) : null;
      }
      function mobileRoundSub(r) {
        var bits = [];
        if (r.up_buy[0] > 0) bits.push('买Up ' + fmt.shares(r.up_buy[0]) + '@' + fmt.price(r.up_buy[1] / r.up_buy[0]));
        if (r.down_buy[0] > 0) bits.push('买Dn ' + fmt.shares(r.down_buy[0]) + '@' + fmt.price(r.down_buy[1] / r.down_buy[0]));
        if (!bits.length) {
          if (r.up_sell[0] > 0) bits.push('卖Up ' + fmt.shares(r.up_sell[0]) + '@' + fmt.price(r.up_sell[1] / r.up_sell[0]));
          if (r.down_sell[0] > 0) bits.push('卖Dn ' + fmt.shares(r.down_sell[0]) + '@' + fmt.price(r.down_sell[1] / r.down_sell[0]));
        }
        var dt = buyDtOf(r);
        if (dt != null) bits.push(fmt.rel(dt));
        if (r.fills) bits.push(r.fills + '笔');
        return bits.length ? h('div.show-s.rsub', bits.join(' · ')) : null;
      }
      var roundCols = [
        { label: '开盘', key: 't', num: true, get: function (r) { return r.start_ts; }, cell: function (r) {
          return h('div',
            h('a.nw', { href: PB.link('round', r.slug, { params: { a: d.wallet } }) }, fmt.time(r.start_ts, ctx.days > 1)),
            mobileRoundSub(r));
        } },
        { label: '结果', key: 'w', cell: function (r) { return h('span.nw', winnerTag(r.winner), flawTag(r.flaw)); } },
        { label: '买入时间', key: 'bt', num: true, cls: 'hide-s',
          tip: '这一轮按买入金额加权的平均买入点(相对开盘时刻); 鼠标停上去看首笔买入与距收盘时间',
          get: buyDtOf,
          cell: function (r) {
            var pr = perRoundTiming && perRoundTiming[r.slug];
            if (pr) {
              var dur = Math.max(0, r.end_ts - r.start_ts);
              var left = dur && pr[1] >= 0 && pr[1] <= dur ? ' (距收盘 ' + fmt.span(dur - pr[1]) + ')' : '';
              var tip = '平均买入 ' + fmt.rel(pr[1]) + left + '\n首笔买入 ' + fmt.rel(pr[0]) + (r.last_ts ? ' · 末笔成交 ' + fmt.rel(r.last_ts - r.start_ts) : '');
              return h('span.nw', { title: tip }, fmt.rel(pr[1]));
            }
            var dt = buyDtOf(r);
            if (dt == null) return h('span.muted', '–');
            return h('span.nw.muted', { title: '首笔成交相对开盘(逐笔加权均点加载中)' }, fmt.rel(dt));
          } },
        { label: 'Up 买 / 卖', key: 'u', cls: 'hide-s', cell: function (r) { return sideCell(r.up_buy, r.up_sell); } },
        { label: 'Down 买 / 卖', key: 'dn', cls: 'hide-s', cell: function (r) { return sideCell(r.down_buy, r.down_sell); } },
        { label: '结算时持有', key: 'net', cls: 'hide-m', cell: function (r) { return netCell(r.up_net, r.down_net); } },
        { label: '笔数', key: 'fl', num: true, cls: 'hide-m',
          tip: '这一轮该地址的总成交笔数(含吃单与挂单); 鼠标停上去看首末笔持续时长',
          get: function (r) { return r.fills || 0; },
          cell: function (r) {
            var span = r.first_ts && r.last_ts && r.last_ts > r.first_ts ? '持续 ' + fmt.span(r.last_ts - r.first_ts) + ' (' + fmt.rel(r.first_ts - r.start_ts) + ' ~ ' + fmt.rel(r.last_ts - r.start_ts) + ')' : '单笔或同秒成交';
            return h('span.nw', { title: '共 ' + (r.fills || 0) + ' 笔 · ' + span }, String(r.fills || 0));
          } },
        { label: '挂单占比', key: 'mk', num: true, cls: 'hide-m', get: function (r) { return r.maker / Math.max(1e-9, r.maker + r.taker); }, cell: function (r) { return fmt.pct(r.maker, r.maker + r.taker); } },
        { label: '手续费', key: 'f', num: true, cls: 'hide-m', get: function (r) { return r.fee; }, cell: function (r) { return fmt.money(r.fee); } },
        { label: '盈亏', key: 'p', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
        { label: '', key: 'vs', cell: function (r) { return h('a.small.button', { href: PB.link('versus', d.wallet, { params: { r: r.slug } }), title: '它这一轮和谁成交、在哪些价位' }, '对手方'); } }
      ];
      function pickBucket(bid) {
        bucketFilter = bid;
        PB.setParams({ bt: bid == null ? '' : bid });
        drawRounds();
      }
      function drawTiming() {
        if (!lastVersus) return;
        tmBox.innerHTML = '';
        tmBox.appendChild(ui.timing(lastVersus, {
          activeBucket: bucketFilter,
          onPickBucket: function (bid) {
            pickBucket(bid);
            if (bid != null) PB.jumpTo('addr-rounds');
          }
        }));
      }
      function drawRounds() {
        roundsBox.innerHTML = '';
        bucketChipBox.innerHTML = '';
        if (bucketFilter != null && lastVersus && lastVersus.timing) {
          var lb = ui.timingBucketLabel(bucketFilter, lastVersus.timing.round_secs || 0, lastVersus.timing.round_secs_mixed);
          bucketChipBox.appendChild(h('span.chip',
            '买入时段: ' + lb.label + ' ',
            h('button.cp-more', { type: 'button', onclick: function () { pickBucket(null); drawTiming(); } }, '✕')));
        }
        var list = d.rounds.filter(function (r) {
          if (rf === 'win' && !(r.pnl > 0)) return false;
          if (rf === 'loss' && !(r.pnl < 0)) return false;
          if (rf === 'up' && r.winner !== 'Up') return false;
          if (rf === 'down' && r.winner !== 'Down') return false;
          var hasU = r.up_buy[0] > 0, hasD = r.down_buy[0] > 0;
          if (bf === 'up' && !(hasU && !hasD)) return false;
          if (bf === 'down' && !(hasD && !hasU)) return false;
          if (bf === 'both' && !(hasU && hasD)) return false;
          if (bf === 'pre' && !(r.pre_volume > 0)) return false;
          // 每一轮的买入时段要等 /api/versus 回来才知道, 没回来时先不筛
          if (bucketFilter != null && perRoundTiming) {
            var pr = perRoundTiming[r.slug];
            if (!pr) return false;
            if (pr.length >= 3) {
              if (!((pr[2] & (1 << bucketFilter)) !== 0)) return false;
            } else {
              var dur = Math.max(1, r.end_ts - r.start_ts);
              var bi = pr[1] < 0 ? 0 : Math.min(4, Math.max(0, Math.floor(pr[1] * 5 / dur))) + 1;
              if (bi !== bucketFilter) return false;
            }
          }
          return true;
        });
        // 筛过的: 一共赚了还是亏了
        var some = list.length < d.rounds.length;
        roundStat.innerHTML = '';
        if (some) roundStat.append('筛出 ' + fmt.int(list.length) + ' / ' + fmt.int(d.rounds.length) + ' 轮 · 合计 ', ui.money(list.reduce(function (a, r) { return a + r.pnl; }, 0)),
          list.length ? ' · 胜率 ' + fmt.pct(list.filter(function (r) { return r.pnl > 0; }).length, list.length) : '');
        roundsBox.appendChild(ui.table(roundCols, list, { id: 'rounds', limit: 100, sortKey: 't', rowClick: function (r) { PB.go('round', r.slug, { a: d.wallet }); }, empty: '没有符合条件的轮次' }));
      }
      function mkRfSeg() {
        return ui.seg([['', '全部'], ['win', '盈利'], ['loss', '亏损'], ['up', 'Up 赢'], ['down', 'Down 赢']], rf, function (v) {
          rf = v;
          PB.setParams({ rf: v });
          var n = mkRfSeg(); rfSeg.replaceWith(n); rfSeg = n;
          drawRounds();
        });
      }
      var rfSeg = mkRfSeg();
      var bfSel = h('select', { 'aria-label': '买法筛选', onchange: function () { bf = bfSel.value; PB.setParams({ bf: bf }); drawRounds(); } },
        [['', '全部买法'], ['up', '只买 Up'], ['down', '只买 Down'], ['both', '两边都买'], ['pre', '含盘前成交']].map(function (o) {
          return h('option', { value: o[0], selected: o[0] === bf }, o[1]);
        }));
      drawRounds();
      var roundsCard = ui.card('每一轮 (' + fmt.int(d.rounds.length) + ' 轮)', h('div', h('div.toolbar', bfSel, bucketChipBox, roundStat), roundsBox), rfSeg);
      roundsCard.id = 'addr-rounds';
      el.appendChild(roundsCard);

      function applyVersus(lv) {
        lastVersus = lv;
        lvBox.innerHTML = '';
        lvBox.appendChild(ui.levels(lv, { limit: 15 }));
        drawTiming();
        var tm = lv && lv.timing;
        if (tm && tm.buy_fills && tm.avg_dt != null) {
          var rs = tm.round_secs || 0;
          var avgS = Math.round(tm.avg_dt);
          var left = rs && !tm.round_secs_mixed && avgS >= 0 && avgS <= rs ? ' · 距收盘 ' + fmt.span(rs - avgS) : '';
          buyStatVal.textContent = fmt.rel(tm.avg_dt);
          buyStatSub.innerHTML = '';
          buyStatSub.appendChild(document.createTextNode('中位 ' + fmt.rel(tm.median_dt) + left));
          buyStatSub.appendChild(h('br'));
          var line2 = (tm.pre_usd > 0 && tm.live_usd > 0 && tm.live_avg_dt != null)
            ? '盘中均点 ' + fmt.rel(tm.live_avg_dt) + ' · 首笔 ' + fmt.rel(tm.first_median_dt)
            : '首笔中位 ' + fmt.rel(tm.first_median_dt) + ' · 按买入额加权';
          buyStatSub.appendChild(document.createTextNode(line2));
          perRoundTiming = tm.per_round || null;
          drawRounds();
        } else {
          buyStatVal.textContent = '–';
          buyStatSub.textContent = lv && lv.missing ? '逐笔成交补拉中…' : '所选日期无买入成交';
        }
        if (PB.restoreScroll) PB.restoreScroll();
      }
      // 后台刷新时同一个地址、同一段日期且 progress.stamp 没变才复用缓存, 避免比主统计慢一轮
      var lvPage = JSON.stringify([d.wallet, ctx.market, ctx.end, ctx.days]);
      var lvKey = lvPage + (d.progress ? d.progress.stamp : '');
      if (lvMemo && lvMemo.key === lvKey && Date.now() - lvMemo.at < 60000) {
        applyVersus(lvMemo.data);
      } else {
        // 又统计了几轮: 新的回来之前先摆着上次的, 不然两张卡片一收一放, 下面的内容跟着跳
        if (lvMemo && lvMemo.page === lvPage) applyVersus(lvMemo.data);
        PB.api('/api/versus?' + PB.qs({ wallet: d.wallet, market: ctx.market, end: ctx.end, days: ctx.days, lite: 1 }), { signal: ctx.subSignal || ctx.signal }).then(function (lv) {
          lvMemo = { key: lvKey, page: lvPage, at: Date.now(), data: lv };
          if (!el.isConnected) return;   // 已经换页了
          applyVersus(lv);
        }).catch(function (e) {
          if (PB.aborted(e) || !el.isConnected) return;
          lvBox.innerHTML = ''; lvBox.appendChild(ui.error(e));
          tmBox.innerHTML = ''; tmBox.appendChild(ui.error(e));
          buyStatSub.textContent = initFirstMed != null ? '首笔入场中位(逐笔加载失败)' : '加载失败';
        });
      }
    }
  };

  function sideCell(buy, sell) {
    var parts = [];
    if (buy[0] > 0) parts.push(h('div', '买 ' + fmt.shares(buy[0]) + ' 份 @' + fmt.price(buy[1] / buy[0])));
    if (sell[0] > 0) parts.push(h('div.muted', '卖 ' + fmt.shares(sell[0]) + ' 份 @' + fmt.price(sell[1] / sell[0])));
    return parts.length ? parts : h('span.muted', '–');
  }
  function netCell(up, down) {
    var out = [['up', 'Up ', up], ['down', 'Down ', down]].filter(function (x) { return Math.abs(x[2]) >= 0.01; }).map(function (x) {
      return x[2] > 0 ? h('span.tag.' + x[0], x[1] + fmt.shares(x[2])) : h('span.tag.' + x[0], {
        title: '卖的比买的多 ' + fmt.shares(-x[2]) + ' 份: 多出来的不是在成交里买的, 一般是拿 USDC 拆分(split)出来的, 一份 Up 加一份 Down 花 1 USDC; 盈亏里已经按这个算了'
      }, x[1] + '多卖 ' + fmt.shares(-x[2]));
    });
    return out.length ? out : h('span.muted', '平掉了');
  }

  // ---------- 某一天的轮次 ----------
  views.rounds = {
    title: '轮次复盘',
    load: function (ctx) { return PB.api('/api/rounds?' + PB.qs({ market: ctx.market, day: ctx.end }), { signal: ctx.signal }); },
    render: function (ctx, d, el) {
      var day = d.day;
      var now = Date.now() / 1000;
      var rounds = d.rounds || [];
      var mkInfo = (PB.meta.markets || []).filter(function (x) { return x.key === ctx.market; })[0];
      var stepSec = (mkInfo && mkInfo.secs) ? mkInfo.secs : (rounds.length ? Math.round(rounds[0].end_ts - rounds[0].start_ts) : 300);
      var stepMin = (stepSec > 0 && stepSec < 3600 && (3600 % stepSec === 0)) ? Math.round(stepSec / 60) : 0;
      var numCols = stepMin ? Math.round(60 / stepMin) : 0;

      function roundState(r) {
        if (r.winner === 'Up') return 'up';
        if (r.winner === 'Down') return 'down';
        if (r.winner === '平') return 'tie';
        if (r.winner) return 'other';
        if (r.start_ts > now) return 'future';
        if (r.end_ts > now) return 'live';
        return 'wait';
      }
      function stateTag(r) {
        if (r.winner) return winnerTag(r.winner);
        if (r.start_ts > now) return h('span.tag.flat', '未开盘');
        if (r.end_ts > now) return h('span.tag.live', '进行中');
        return h('span.tag.wait', '等结算');
      }
      function stateText(r) {
        if (r.winner === 'Up') return '▲ Up 赢';
        if (r.winner === 'Down') return '▼ Down 赢';
        if (r.winner === '平') return '＝ 平局';
        if (r.winner) return r.winner;
        if (r.start_ts > now) return '未开盘';
        if (r.end_ts > now) return '● 正在进行';
        return '等结算';
      }
      function hourKeyOf(r) {
        return PB.pad(PB.zoned(r.start_ts).h);
      }
      function roundRangeText(r) {
        return fmt.range(r.start_ts, r.end_ts);
      }

      // 一轮成交了多少: 统计好的写金额(USDC, 按吃单那一边算); 还没统计的只有 Polymarket 给的成交份数
      function volText(r, brief) {
        if (r.taker_volume != null) return (brief ? '额 ' + fmt.compact(r.taker_volume) : '成交额 ' + fmt.money(r.taker_volume, 0) + ' USDC');
        return r.shares ? (brief ? '' : '成交 ') + (brief ? fmt.compact(r.shares) : fmt.shares(r.shares)) + ' 份' : null;
      }
      var started = [], future = [], liveRound = null, waitCount = 0;
      var totalTakerVol = 0, totalPreVol = 0, fetchedVolCount = 0;
      var maxVol = 0, hotRound = null, hotShares = null;
      var settledCount = 0;
      // 按时间顺序计算每一轮所属的连续连涨/连跌段(遇到平/未结算/未开盘断开)
      var allRuns = [], curRun = null;
      var streakOf = Object.create(null);
      var longestUpRun = null, longestDnRun = null, maxRunLen = 0;
      // 按小时分组(保序, 自动兼容部分交易时段与夏令时重复小时)
      var hrGroups = [], hrByKey = Object.create(null), maxPerHour = 0;
      rounds.forEach(function (r) {
        var st = roundState(r);
        if (r.start_ts <= now || r.winner) started.push(r);
        else future.push(r);
        if (st === 'live' && !liveRound) liveRound = r;
        if (st === 'wait') waitCount++;
        if (r.winner) settledCount++;
        if (r.winner === 'Up' || r.winner === 'Down') {
          if (curRun && curRun.side === r.winner) {
            curRun.rounds.push(r);
            curRun.end_ts = r.end_ts;
            curRun.len = curRun.rounds.length;
          } else {
            curRun = { id: allRuns.length + 1, side: r.winner, rounds: [r], start_ts: r.start_ts, end_ts: r.end_ts, len: 1 };
            allRuns.push(curRun);
          }
        } else {
          curRun = null;
        }
        if ((r.start_ts <= now || r.winner) && (r.shares || 0) > (hotShares ? hotShares.shares : 0)) hotShares = r;
        if (r.taker_volume != null) {
          fetchedVolCount++;
          if (r.taker_volume > maxVol) { maxVol = r.taker_volume; hotRound = r; }
          totalTakerVol += r.taker_volume;
          totalPreVol += (r.pre_volume || 0);
        }
        var z = PB.zoned(r.start_ts);
        var hk = PB.pad(z.h);
        var slotIdx = stepMin ? Math.floor(z.mi / stepMin) : -1;
        var lastG = hrGroups.length ? hrGroups[hrGroups.length - 1] : null;
        if (!lastG || lastG.key !== hk || (slotIdx >= 0 && lastG.slots && lastG.slots[slotIdx])) {
          lastG = { key: hk, items: [], slots: numCols ? new Array(numCols) : null, up: 0, down: 0, tie: 0, live: false, wait: 0, started: 0 };
          hrGroups.push(lastG);
        }
        lastG.items.push(r);
        if (slotIdx >= 0 && lastG.slots) lastG.slots[slotIdx] = r;
        if (st === 'up') lastG.up++;
        else if (st === 'down') lastG.down++;
        else if (st === 'tie') lastG.tie++;
        else if (st === 'live') lastG.live = true;
        else if (st === 'wait') lastG.wait++;
        if (r.start_ts <= now || r.winner) lastG.started++;
        if (lastG.items.length > maxPerHour) maxPerHour = lastG.items.length;
        hrByKey[hk] = (hrByKey[hk] || 0) + 1;
      });
      // 最活跃的一轮比成交额, 和下面写的数、表里的一样; 一轮都还没统计好时才比份数
      hotRound = hotRound || hotShares;
      // 若市场配置未标明子小时步长但每小时存在多轮，则按实际密度回退为 15m 或 5m 列网
      if (!numCols && maxPerHour > 1) {
        stepMin = maxPerHour <= 4 ? 15 : 5;
        numCols = Math.round(60 / stepMin);
        hrGroups.forEach(function (g) {
          g.slots = new Array(numCols);
          g.items.forEach(function (r) {
            var si = Math.min(numCols - 1, Math.floor(PB.zoned(r.start_ts).mi / stepMin));
            g.slots[si] = r;
          });
        });
      }

      var runById = Object.create(null);
      var streak4Count = 0;
      var latestRun = allRuns.length ? allRuns[allRuns.length - 1] : null;
      allRuns.forEach(function (run) {
        runById[run.id] = run;
        if (run.len > maxRunLen) maxRunLen = run.len;
        if (run.side === 'Up' && (!longestUpRun || run.len > longestUpRun.len)) longestUpRun = run;
        if (run.side === 'Down' && (!longestDnRun || run.len > longestDnRun.len)) longestDnRun = run;
        if (run.len >= 4) streak4Count++;
        run.rounds.forEach(function (r, idx) {
          streakOf[r.slug] = { runId: run.id, side: run.side, pos: idx + 1, len: run.len, run: run };
        });
      });

      var isSubHourly = numCols > 1;
      var hourKeys = Object.keys(hrByKey).sort();
      var latestStarted = started.length ? started[started.length - 1] : null;

      var showFut = ctx.params.fut === '1';
      var resFilter = ctx.params.rf || '';
      var hourFilter = ctx.params.h && hrByKey[ctx.params.h] ? ctx.params.h : '';
      var searchQ = ctx.params.q || '';
      // 一天只有一轮的画不出走势, 也没有切换按钮
      var mapView = ctx.params.mv === 'chart' && rounds.length > 1 ? 'chart' : 'map';
      var rawSt = ctx.params.st;
      var stMode = (rawSt === '0' || rawSt === 'max' || rawSt === '4' || rawSt === '5' || rawSt === '6') ? rawSt : '4';
      // 选中的那一段连涨 / 连跌: 地址栏里记它第一轮的开盘时间(段会变长, 编号会变, 开头不变)
      var pickedRun = allRuns.filter(function (run) { return String(run.start_ts) === ctx.params.run; })[0];
      var selectedRunId = pickedRun ? pickedRun.id : 0;
      var hoveredRunId = 0;
      function pickRun(id) {
        selectedRunId = id;
        PB.setParams({ run: id ? runById[id].start_ts : '' });
      }

      function isRunMarked(run) {
        if (!run || stMode === '0') return false;
        if (stMode === 'max') return maxRunLen >= 2 && run.len === maxRunLen;
        return run.len >= (+stMode || 4);
      }
      function markedCounts() {
        var up = 0, dn = 0;
        allRuns.forEach(function (run) {
          if (isRunMarked(run)) {
            if (run.side === 'Up') up++;
            else dn++;
          }
        });
        return { up: up, dn: dn };
      }

      function matchesRes(r) {
        if (resFilter === 'up') return r.winner === 'Up';
        if (resFilter === 'down') return r.winner === 'Down';
        if (resFilter === 'tie') return r.winner === '平';
        if (resFilter === 'settled') return !!r.winner;
        return true;
      }
      function matchesStreak(r) {
        if (selectedRunId) {
          var s = streakOf[r.slug];
          return !!(s && s.runId === selectedRunId);
        }
        return true;
      }
      function matchesSearch(r, qLow) {
        if (!qLow) return true;
        // 14:30、1430 都认。轮次编号里带着一长串时间戳, 地址是 40 位的数字字母, 只打几个数字的不拿去比, 不然随便几个数字都能对上一堆
        var range = roundRangeText(r), few = /^\d{1,3}$/.test(qLow);
        if (range.indexOf(qLow) >= 0 || (/^\d{3,4}$/.test(qLow) && range.replace(/:/g, '').indexOf(qLow) >= 0)) return true;
        if (r.slug && /[a-z]|\d{8}/.test(qLow) && r.slug.toLowerCase().indexOf(qLow) >= 0) return true;
        var people = [r.best && r.best.who, r.worst && r.worst.who];
        for (var i = 0; i < people.length; i++) {
          var p = people[i];
          if (!p) continue;
          var w = p[0] || '', nm = p[1] || '', rm = PB.remarks[w] || '';
          if ((!few && w.toLowerCase().indexOf(qLow) >= 0) || nm.toLowerCase().indexOf(qLow) >= 0 || rm.toLowerCase().indexOf(qLow) >= 0) return true;
        }
        return false;
      }

      // 悬停卡片(即时浮窗, 鼠标扫过色块或走势节点零延迟查看详情与连涨跌位置)
      var hoverTip = h('div.charttip');
      document.body.appendChild(hoverTip);
      var tipOff = null;   // 走势图上的竖线, 跟着提示一起收
      var tipSlug = '';    // 触屏: 框里正写着"再点一下打开"的是哪一轮
      function hideTip() { hoverTip.style.display = 'none'; hoverTip.classList.remove('tap'); hoverTip.onclick = null; tipSlug = ''; if (tipOff) tipOff(); }
      function posTip(e) {
        var tw = hoverTip.offsetWidth || 220, th = hoverTip.offsetHeight || 80;
        var x = e.clientX + 14, y = e.clientY + 14;
        if (x + tw > window.innerWidth - 10) x = Math.max(8, e.clientX - tw - 14);
        if (y + th > window.innerHeight - 10) y = Math.max(8, e.clientY - th - 14);
        hoverTip.style.left = x + 'px';
        hoverTip.style.top = y + 'px';
      }
      function showTip(e, r, extraLine) {
        tipSlug = '';
        hoverTip.innerHTML = '';
        hoverTip.appendChild(h('b', roundRangeText(r) + ' · ' + stateText(r)));
        if (extraLine) hoverTip.appendChild(h('div.muted', extraLine));
        var si = streakOf[r.slug];
        if (si && si.len >= 2) {
          hoverTip.appendChild(h('div.' + (si.side === 'Up' ? 'ud-up' : 'ud-dn'),
            (si.side === 'Up' ? '▲ ' : '▼ ') + si.len + ' 连' + (si.side === 'Up' ? '涨' : '跌') +
            ' · 第 ' + si.pos + '/' + si.len + ' 轮 (' + fmt.time(si.run.start_ts) + '–' + fmt.time(si.run.end_ts) + ')'));
        }
        var volParts = [volText(r) || '还没有成交'];
        if (r.fetched) volParts.push(fmt.int(r.traders) + ' 地址');
        hoverTip.appendChild(h('div', volParts.join(' · ')));
        if (r.pre_volume != null && r.pre_volume > 0) {
          hoverTip.appendChild(h('div.muted', '盘前成交 ' + fmt.money(r.pre_volume, 0) + ' (' + ui.prePct(r.pre_volume, r.taker_volume) + ')'));
        }
        if (r.best) {
          var bNm = ui.displayName(r.best.who[0], r.best.who[1]) || fmt.addr(r.best.who[0]);
          hoverTip.appendChild(h('div', '最赚: ', bNm, ' ', h('span.gain', fmt.signed(r.best.pnl))));
        }
        if (r.worst) {
          var wNm = ui.displayName(r.worst.who[0], r.worst.who[1]) || fmt.addr(r.worst.who[0]);
          hoverTip.appendChild(h('div', '最亏: ', wNm, ' ', h('span.loss', fmt.signed(r.worst.pnl))));
        }
        if (r.flaw) hoverTip.appendChild(h('div.flawtext', '成交没对上: ' + r.flaw));
        hoverTip.style.display = 'block';
        posTip(e);
      }
      // 触屏: 点一下看这一轮的数, 在原处(或者点浮窗)再点一下才打开; 点图、格子以外的地方就收起来
      function tapAgain(slug) {
        tipSlug = slug;
        hoverTip.appendChild(h('div.muted', '再点一下打开这一轮'));
        hoverTip.classList.add('tap');
        hoverTip.onclick = function () { hideTip(); PB.go('round', slug); };
      }
      function tapAway(e) { if (!(chartWrap && chartWrap.contains(e.target)) && !hoverTip.contains(e.target) && !(e.target.closest && e.target.closest('.rmap-cell'))) hideTip(); }
      window.addEventListener('scroll', hideTip, { passive: true });
      document.addEventListener('pointerdown', tapAway);
      if (PB.onCleanup) PB.onCleanup(function () {
        window.removeEventListener('scroll', hideTip);
        document.removeEventListener('pointerdown', tapAway);
        if (hoverTip.parentNode) hoverTip.parentNode.removeChild(hoverTip);
      });
      function bindTip(node, r, twice) {
        var si = streakOf[r.slug], touch = false;
        node.addEventListener('pointerenter', function (e) {
          if (e.pointerType !== 'touch') {
            showTip(e, r);
            if (si && si.len >= 2) { hoveredRunId = si.runId; syncRunHighlight(); }
          }
        });
        node.addEventListener('pointermove', function (e) { if (hoverTip.style.display === 'block') posTip(e); });
        node.addEventListener('pointerleave', function (e) {
          if (e.pointerType === 'touch') return;   // 手指一抬起来就会有, 不是移走了
          hideTip();
          if (hoveredRunId) { hoveredRunId = 0; syncRunHighlight(); }
        });
        node.addEventListener('pointerdown', function (e) { touch = e.pointerType === 'touch'; });
        node.addEventListener('click', function (e) {
          if (twice && touch && tipSlug !== r.slug) {
            e.preventDefault();
            hideTip();
            showTip(e, r);
            tapAgain(r.slug);
            return;
          }
          hideTip();
        });
        return node;
      }

      // ---------- 顶部标题与快捷按钮 ----------
      var jumpTarget = liveRound || latestStarted;
      var jumpBtn = jumpTarget ? h('a.button.small.primary', { href: PB.link('round', jumpTarget.slug) },
        liveRound ? '看进行中 (' + fmt.time(liveRound.start_ts) + ') →' : '看最新一轮 (' + fmt.time(latestStarted.start_ts) + ') →') : null;
      var futBtn = future.length ? h('button.small', { type: 'button', onclick: function () {
        showFut = !showFut;
        PB.setParams({ fut: showFut ? '1' : '' });
        syncFutBtn();
        refreshResSeg();
        drawTable();
      } }) : null;
      function syncFutBtn() {
        if (!futBtn) return;
        futBtn.textContent = showFut ? '隐藏未开盘' : '显示未开盘 (' + future.length + ')';
      }
      syncFutBtn();
      var subParts = [
        '共 ' + rounds.length + ' 轮',
        mkInfo ? (mkInfo.dated ? '按交易日开盘' : '每轮 ' + fmt.span(mkInfo.secs)) : null,
        '时区 ' + PB.meta.tz,
        ctx.days > 1 ? '当前选了近 ' + ctx.days + ' 天，轮次复盘仅展示最后一天' : null
      ].filter(Boolean);
      el.appendChild(h('div.pagehead',
        h('h2', ui.marketLabel(ctx.market) + ' · ' + PB.dates.label(day) + ' 轮次复盘'),
        h('div.pagesub', subParts.join(' · ')),
        (jumpBtn || futBtn) ? h('div.headbtns', jumpBtn, futBtn) : null));
      el.appendChild(ui.progress(d.progress));

      // ---------- 交互状态同步(地图标记 / 走势图 / 连涨跌锁定 / 时段筛选) ----------
      var gridEl = null;
      var mapWrap = null;
      var chartWrap = null;
      var rmapNoteEl = null;
      var rmapHintEl = null;
      var rowByHour = Object.create(null);
      var itemRefs = [];   // [{el, r, si, badge}]
      var viewSeg = null;
      var stSeg = null;
      var hourSel = null;

      function syncRunHighlight() {
        if (!gridEl) return;
        gridEl.classList.toggle('has-lock', !!selectedRunId);
        var hlId = hoveredRunId || selectedRunId;
        itemRefs.forEach(function (it) {
          it.el.classList.toggle('run-hl', !!(hlId && it.si && it.si.runId === hlId));
        });
      }
      function updateMapFooter() {
        if (rmapNoteEl) {
          var mc = markedCounts();
          if (stMode === '0') {
            rmapNoteEl.textContent = '当前未标出连续段 · 切到「最长 / ≥4 / ≥5 / ≥6」可高亮单边连涨跌';
          } else if (stMode === 'max') {
            rmapNoteEl.textContent = maxRunLen >= 2
              ? '当日最长连续 ' + maxRunLen + ' 轮：涨 ' + mc.up + ' 段 · 跌 ' + mc.dn + ' 段 · ' + (mapView === 'map' ? '格子里的数字是连续几轮' : '高亮线段为最长连续走势')
              : '当日暂无连续同向走势';
          } else {
            rmapNoteEl.textContent = (mc.up + mc.dn) > 0
              ? '连续 ' + stMode + ' 轮以上的：涨 ' + mc.up + ' 段 · 跌 ' + mc.dn + ' 段 · ' + (mapView === 'map' ? '格子里的数字是连续几轮' : '高亮线段为连续 ' + stMode + ' 轮以上走势')
              : '当日暂无连续 ' + stMode + ' 轮以上的单边走势';
          }
        }
        if (rmapHintEl) {
          rmapHintEl.textContent = mapView === 'chart'
            ? '纵轴为累计净涨跌 (Up +1 / Down -1) · 点节点进入单轮'
            : (isSubHourly ? '点小时筛选该时段 · 点一格进入单轮' : '点卡片进入单轮');
        }
      }
      function syncMarks() {
        if (gridEl && isSubHourly) {
          gridEl.classList.toggle('plain', stMode === '0');
        }
        itemRefs.forEach(function (it) {
          var marked = !!(it.si && isRunMarked(it.si.run));
          it.el.classList.toggle('mk', marked);
          if (it.badge) it.badge.hidden = !marked;
        });
        updateMapFooter();
        if (mapView === 'chart' && chartWrap) renderTrendChart();
      }
      function syncVisualFilter() {
        if (gridEl && isSubHourly) {
          gridEl.classList.toggle('has-hour', !!hourFilter);
          Object.keys(rowByHour).forEach(function (hk) {
            rowByHour[hk].forEach(function (row) { row.classList.toggle('active', hourFilter === hk); });
          });
        }
        itemRefs.forEach(function (it) {
          var dimByRes = !!(resFilter && !matchesRes(it.r));
          it.el.classList.toggle('dim', dimByRes);
        });
        syncRunHighlight();
        if (mapView === 'chart' && chartWrap) renderTrendChart();
      }
      function selectRun(runId) {
        pickRun(selectedRunId === runId ? 0 : runId);
        if (selectedRunId) {
          // 要看的是这一段: 别的筛选、搜的字都清掉, 不然可能一轮也不剩
          hourFilter = '';
          if (hourSel) hourSel.value = '';
          clearTimeout(searchTimer);
          searchQ = searchInput.value = '';
          if (resFilter) {
            var rObj = runById[selectedRunId];
            if ((resFilter === 'up' && rObj && rObj.side !== 'Up') || (resFilter === 'down' && rObj && rObj.side !== 'Down') || resFilter === 'tie') {
              resFilter = '';
              PB.setParams({ rf: '' });
              refreshResSeg();
            }
          }
          PB.setParams({ h: '', q: '' });
        }
        syncVisualFilter();
        drawTable();
      }
      function setStMode(mode) {
        stMode = mode;
        PB.setParams({ st: stMode === '4' ? '' : stMode });
        if (stSeg) {
          var n = mkStSeg();
          stSeg.replaceWith(n);
          stSeg = n;
        }
        syncMarks();
        drawTable();
      }
      function setMapView(mv) {
        mapView = mv;
        PB.setParams({ mv: mapView === 'map' ? '' : mapView });
        if (viewSeg) {
          var n = mkViewSeg();
          viewSeg.replaceWith(n);
          viewSeg = n;
        }
        if (mapWrap) mapWrap.hidden = mapView !== 'map';
        if (chartWrap) {
          chartWrap.hidden = mapView !== 'chart';
          if (mapView === 'chart') renderTrendChart();
        }
        updateMapFooter();
      }
      function applyHourSelection(hk) {
        pickRun(0);
        hourFilter = hk;
        var flippedFut = false;
        if (hourFilter && !showFut) {
          var hasStartedInHr = rounds.some(function (r) { return hourKeyOf(r) === hourFilter && (r.start_ts <= now || r.winner); });
          if (!hasStartedInHr) {
            showFut = true;
            flippedFut = true;
            syncFutBtn();
            PB.setParams({ fut: '1', h: hourFilter });
          } else {
            PB.setParams({ h: hourFilter });
          }
        } else {
          PB.setParams({ h: hourFilter });
        }
        if (hourSel) hourSel.value = hourFilter;
        if (flippedFut) refreshResSeg();
        syncVisualFilter();
        drawTable();
      }
      function toggleHour(hk) {
        applyHourSelection(hourFilter === hk ? '' : hk);
      }

      // ---------- 累计走势图(SVG) ----------
      function svgEl(tag, attrs, text) {
        var n = document.createElementNS('http://www.w3.org/2000/svg', tag);
        if (attrs) Object.keys(attrs).forEach(function (k) { if (attrs[k] != null) n.setAttribute(k, String(attrs[k])); });
        if (text != null) n.textContent = text;
        return n;
      }
      // 按卡片的实际宽度画(手机上也是正常大小的字), 转屏、窗口变宽时重画
      function renderTrendChart() {
        if (!chartWrap) return;
        hideTip();
        chartWrap.innerHTML = '';
        if (!settledCount) {
          chartWrap.appendChild(h('div.empty', '暂无已结算轮次，等待首轮结算后生成走势图'));
          return;
        }
        chartWrap.appendChild(charts.responsive(trendSvg));
      }
      function trendSvg(W) {
        var pts = [{ idx: 0, y: 0, up: 0, dn: 0, r: null, st: null, si: null }];
        var cumUp = 0, cumDn = 0;
        rounds.forEach(function (r) {
          if (!r.winner) return;
          if (r.winner === 'Up') cumUp++;
          else if (r.winner === 'Down') cumDn++;
          pts.push({ idx: pts.length, y: cumUp - cumDn, up: cumUp, dn: cumDn, r: r, st: roundState(r), si: streakOf[r.slug] });
        });
        var n = pts.length - 1;
        var minY = 0, maxY = 0;
        pts.forEach(function (p) { if (p.y < minY) minY = p.y; if (p.y > maxY) maxY = p.y; });
        var rawSpan = Math.max(4, maxY - minY);
        var yPad = Math.max(1, Math.ceil(rawSpan * 0.16));
        var yLo = minY - yPad, yHi = maxY + yPad;
        var H = charts.height(260, W), pL = 42, pR = W < 480 ? 12 : 24, pT = 22, pB = 28;
        var pw = W - pL - pR, ph = H - pT - pB;
        function xOf(i) { return pL + (i / n) * pw; }
        function yOf(v) { return pT + (1 - (v - yLo) / (yHi - yLo)) * ph; }

        var svg = svgEl('svg', { class: 'chart', viewBox: '0 0 ' + W + ' ' + H, role: 'img', 'aria-label': '当日累计净涨跌走势图' });
        // 水平网格与 Y 轴刻度
        var step = Math.max(1, Math.ceil((yHi - yLo) / 5));
        if (step > 2 && step % 2 === 1) step++;
        var firstTick = Math.ceil(yLo / step) * step;
        var seenZero = false;
        for (var tv = firstTick; tv <= yHi; tv += step) {
          var ty = yOf(tv);
          svg.appendChild(svgEl('line', { class: tv === 0 ? 'rm-zero' : 'grid', x1: pL, y1: ty.toFixed(1), x2: W - pR, y2: ty.toFixed(1) }));
          svg.appendChild(svgEl('text', { class: 'tick', x: pL - 7, y: (ty + 3.5).toFixed(1), 'text-anchor': 'end' }, tv > 0 ? '+' + tv : String(tv)));
          if (tv === 0) seenZero = true;
        }
        if (!seenZero) {
          var zy = yOf(0);
          svg.appendChild(svgEl('line', { class: 'rm-zero', x1: pL, y1: zy.toFixed(1), x2: W - pR, y2: zy.toFixed(1) }));
          svg.appendChild(svgEl('text', { class: 'tick', x: pL - 7, y: (zy + 3.5).toFixed(1), 'text-anchor': 'end' }, '0'));
        }
        // X 轴时间刻度
        var tickCount = Math.min(n, 7, Math.max(1, Math.floor(pw / 72)));
        var lastTx = -999;
        for (var ti = 0; ti <= tickCount; ti++) {
          var pi = ti === 0 ? 1 : Math.min(n, Math.round((ti / tickCount) * n));
          var px = xOf(pi);
          if (px - lastTx < 64 && ti < tickCount) continue;
          lastTx = px;
          svg.appendChild(svgEl('text', { class: 'tick', x: px.toFixed(1), y: H - 8, 'text-anchor': ti === tickCount ? 'end' : (ti === 0 ? 'start' : 'middle') }, fmt.time(pts[pi].r.start_ts)));
        }
        // 基线或分色折线
        if (stMode === '0') {
          for (var i = 1; i <= n; i++) {
            var cls = pts[i].st === 'up' ? 'rm-seg-plain-up' : pts[i].st === 'down' ? 'rm-seg-plain-dn' : 'rm-base';
            svg.appendChild(svgEl('line', {
              class: cls,
              x1: xOf(i - 1).toFixed(1), y1: yOf(pts[i - 1].y).toFixed(1),
              x2: xOf(i).toFixed(1), y2: yOf(pts[i].y).toFixed(1)
            }));
          }
        } else {
          var baseStr = pts.map(function (p) { return xOf(p.idx).toFixed(1) + ',' + yOf(p.y).toFixed(1); }).join(' ');
          svg.appendChild(svgEl('polyline', { class: 'rm-base', points: baseStr }));
          // 高亮标出的连续段(与当前锁定段)
          var bySlugIdx = Object.create(null);
          for (var bi = 1; bi <= n; bi++) bySlugIdx[pts[bi].r.slug] = bi;
          var lastLblX = -999;
          allRuns.forEach(function (run) {
            var marked = isRunMarked(run);
            var locked = selectedRunId && run.id === selectedRunId;
            if (!marked && !locked) return;
            var sIdx = bySlugIdx[run.rounds[0].slug];
            var eIdx = bySlugIdx[run.rounds[run.rounds.length - 1].slug];
            if (!sIdx || !eIdx) return;
            var segPts = [];
            for (var k = sIdx - 1; k <= eIdx; k++) segPts.push(xOf(k).toFixed(1) + ',' + yOf(pts[k].y).toFixed(1));
            svg.appendChild(svgEl('polyline', {
              class: run.side === 'Up' ? 'rm-seg-up' : 'rm-seg-dn',
              points: segPts.join(' '),
              opacity: (selectedRunId && !locked) ? '0.28' : '1'
            }));
            var ex = xOf(eIdx), ey = yOf(pts[eIdx].y);
            svg.appendChild(svgEl('circle', {
              class: 'rm-dot ' + (run.side === 'Up' ? 'up' : 'dn'),
              cx: ex.toFixed(1), cy: ey.toFixed(1), r: locked ? '4.5' : '3',
              opacity: (selectedRunId && !locked) ? '0.3' : '1'
            }));
            if (ex - lastLblX >= 22 || locked) {
              lastLblX = ex;
              var ly = run.side === 'Up' ? Math.max(pT + 9, ey - 7) : Math.min(pT + ph - 3, ey + 13);
              svg.appendChild(svgEl('text', {
                class: 'rm-tag ' + (run.side === 'Up' ? 'up' : 'dn'),
                x: ex.toFixed(1), y: ly.toFixed(1), 'text-anchor': 'middle',
                opacity: (selectedRunId && !locked) ? '0.3' : '1'
              }, (run.side === 'Up' ? '+' : '-') + run.len));
            }
          });
        }
        // 交互辅助线与点击进入单轮
        var guide = svgEl('line', { class: 'guide', x1: pL, y1: pT, x2: pL, y2: pT + ph, visibility: 'hidden' });
        var gdot = svgEl('circle', { class: 'rm-dot up', cx: pL, cy: yOf(0), r: '4.5', visibility: 'hidden' });
        var hit = svgEl('rect', { class: 'hit click', x: pL, y: pT, width: pw, height: ph });
        function pointAt(e) {
          var rect = svg.getBoundingClientRect();
          var sx = rect.width ? (e.clientX - rect.left) * (W / rect.width) : pL;
          return pts[Math.max(1, Math.min(n, Math.round(((sx - pL) / pw) * n)))];
        }
        function focusPt(e, pt) {
          var idx = pt.idx;
          var gx = xOf(idx).toFixed(1), gy = yOf(pt.y).toFixed(1);
          guide.setAttribute('x1', gx); guide.setAttribute('x2', gx);
          guide.setAttribute('visibility', 'visible');
          gdot.setAttribute('cx', gx); gdot.setAttribute('cy', gy);
          gdot.setAttribute('class', 'rm-dot ' + (pt.st === 'up' ? 'up' : pt.st === 'down' ? 'dn' : 'tie'));
          gdot.setAttribute('visibility', 'visible');
          var netStr = '累计净涨跌 ' + (pt.y > 0 ? '+' + pt.y : String(pt.y)) + ' (Up ' + pt.up + ' / Down ' + pt.dn + ')';
          showTip(e, pt.r, netStr);
        }
        tipOff = function () {
          guide.setAttribute('visibility', 'hidden');
          gdot.setAttribute('visibility', 'hidden');
        };
        // 鼠标: 扫过看数, 点一下打开。触屏: 点一下看数, 在原处再点一下才打开(手指一离开就会收到 pointerleave, 不能当成移走了)
        var touch = false, tapped = null, tapX = 0;
        hit.addEventListener('pointerdown', function (e) { touch = e.pointerType === 'touch'; });
        hit.addEventListener('pointermove', function (e) { if (e.pointerType !== 'touch') focusPt(e, pointAt(e)); });
        hit.addEventListener('pointerleave', function (e) { if (e.pointerType !== 'touch') hideTip(); });
        hit.addEventListener('click', function (e) {
          var pt = pointAt(e);
          if (touch) {
            // 一屏几百轮, 一轮只有一两个像素: 离上次点的地方不远就算原处, 打开的是正显示着的那一轮。
            // 数已经收起来的不算(点到别处、滚动过), 再点是重新看数
            if (!tapped || tipSlug !== tapped.r.slug || Math.abs(e.clientX - tapX) > 20) {
              tapped = pt; tapX = e.clientX;
              focusPt(e, pt);
              tapAgain(pt.r.slug);
              return;
            }
            pt = tapped;
          }
          hideTip();
          PB.go('round', pt.r.slug);
        });
        svg.appendChild(guide);
        svg.appendChild(gdot);
        svg.appendChild(hit);
        return svg;
      }

      // ---------- KPI 概览卡片 ----------
      if (rounds.length) {
        var udTotal = d.up + d.down;
        var udAll = udTotal + (d.ties || 0);
        var udBar = udAll > 0 ? h('div.ud-bar',
          d.up > 0 ? h('i.up', { style: { width: (d.up * 100 / udAll).toFixed(2) + '%' }, title: 'Up ' + d.up + ' 轮' }) : null,
          d.ties > 0 ? h('i.tie', { style: { width: (d.ties * 100 / udAll).toFixed(2) + '%' }, title: '平 ' + d.ties + ' 轮' }) : null,
          d.down > 0 ? h('i.down', { style: { width: (d.down * 100 / udAll).toFixed(2) + '%' }, title: 'Down ' + d.down + ' 轮' }) : null) : null;
        var udVal = udTotal > 0
          ? h('div', h('div.ud-val',
              h('span.ud-up', '▲ ' + d.up),
              h('span.muted', '/'),
              h('span.ud-dn', '▼ ' + d.down),
              h('small.muted', 'Up ' + fmt.pct(d.up, udTotal))), udBar)
          : h('span.muted', '暂无已结算');
        var udSub = [
          '已结算 ' + settledCount + ' / ' + rounds.length + ' 轮',
          d.ties ? '平 ' + d.ties + ' 轮' : null,
          liveRound ? '进行中 1' : null,
          waitCount ? '等结算 ' + waitCount : null
        ].filter(Boolean).join(' · ');

        // "当前"只在今天、而且最近结算的那一轮就在这一段里时才说; 后来平了的、看过去日子的换个说法
        var lastSettled = rounds.filter(function (r) { return r.winner; }).pop();
        var isToday = day === PB.meta.today;
        var stillOn = !!(latestRun && isToday && streakOf[lastSettled.slug] && streakOf[lastSettled.slug].runId === latestRun.id);
        var runName = latestRun ? (stillOn ? '当前' : isToday ? '最近一段' : '最后一段') + '连' + (latestRun.side === 'Up' ? '涨' : '跌') : '';
        // 从这一天的第一轮就连着的: 前一天末尾可能还接着, 只能说"至少"
        var atLeast = !!latestRun && latestRun.rounds[0] === rounds[0] && rounds.length > 1;
        var streakVal = latestRun
          ? h('button.streak-jump.' + (latestRun.side === 'Up' ? 'up' : 'down'), {
              type: 'button',
              title: '点击高亮' + runName + ' (' + fmt.time(latestRun.start_ts) + '–' + fmt.time(latestRun.end_ts) + '; 只数这一天的轮次' + (atLeast ? ', 从第一轮就连着, 前一天末尾可能还有' : '') + ')',
              onclick: function () { selectRun(latestRun.id); }
            }, (latestRun.side === 'Up' ? '▲ ' : '▼ ') + runName + (atLeast ? ' ≥' : ' ') + latestRun.len + ' 轮')
          : h('span.muted', '暂无连涨/连跌');
        var streakSubNodes = [];
        if (longestUpRun || longestDnRun) {
          streakSubNodes.push('最长: ');
          if (longestUpRun) {
            streakSubNodes.push(h('button.streak-jump.up', {
              type: 'button',
              title: '点击高亮最长连涨 (' + fmt.time(longestUpRun.start_ts) + '–' + fmt.time(longestUpRun.end_ts) + ')',
              onclick: function () { selectRun(longestUpRun.id); }
            }, '▲' + longestUpRun.len + '连(' + fmt.time(longestUpRun.start_ts) + ')'));
          }
          if (longestUpRun && longestDnRun) streakSubNodes.push(' · ');
          if (longestDnRun) {
            streakSubNodes.push(h('button.streak-jump.down', {
              type: 'button',
              title: '点击高亮最长连跌 (' + fmt.time(longestDnRun.start_ts) + '–' + fmt.time(longestDnRun.end_ts) + ')',
              onclick: function () { selectRun(longestDnRun.id); }
            }, '▼' + longestDnRun.len + '连(' + fmt.time(longestDnRun.start_ts) + ')'));
          }
          if (streak4Count) streakSubNodes.push(' · ≥4连 ' + streak4Count + ' 段');
        } else {
          streakSubNodes.push('等待首轮结算');
        }

        var volSub = fetchedVolCount > 0
          ? '盘前 ' + fmt.compact(totalPreVol) + ' (' + ui.prePct(totalPreVol, totalTakerVol) + ') · 统计好的 ' + fetchedVolCount + ' 轮'
          : '已开盘 ' + started.length + ' 轮, 还没有统计好的';

        var hotVal = hotRound
          ? h('a.hot-link', { href: PB.link('round', hotRound.slug) }, roundRangeText(hotRound), stateTag(hotRound))
          : h('span.muted', '暂无');
        var hotSub = hotRound
          ? volText(hotRound) + (hotRound.fetched ? ' · ' + fmt.int(hotRound.traders) + ' 地址' : '') + (hotRound.best ? ' · 最赚 ' + fmt.signed(hotRound.best.pnl) : '')
          : '还没有已开盘的轮次';

        el.appendChild(h('div.stats',
          ui.stat('涨跌分布 (Up / Down)', udVal, udSub),
          ui.stat('连涨 / 连跌极值', streakVal, streakSubNodes),
          ui.stat('当日成交额', fetchedVolCount > 0 ? fmt.compact(totalTakerVol) + ' USDC' : '–', volSub),
          ui.stat('最活跃轮次', hotVal, hotSub)));
      }

      // ---------- 轮次地图 / 走势图卡片 ----------
      function mkViewSeg() {
        return ui.seg([['chart', '走势图'], ['map', '地图']], mapView, function (v) { setMapView(v); });
      }
      function mkStSeg() {
        return ui.seg([['0', '不标'], ['max', '最长'], ['4', '≥4'], ['5', '≥5'], ['6', '≥6']], stMode, function (v) { setStMode(v); });
      }

      if (rounds.length) {
        var cardCtrl = null;
        if (rounds.length > 1) {
          viewSeg = mkViewSeg();
          stSeg = mkStSeg();
          cardCtrl = h('div.rmap-ctrl', viewSeg, h('span.rmap-stgrp', h('span.rmap-lbl', '标出连续'), stSeg));
        }

        if (isSubHourly) {
          var hdrNodes = [h('span')];
          for (var c = 0; c < numCols; c++) {
            hdrNodes.push(h('span.rmap-col', ':' + PB.pad(c * stepMin)));
          }
          hdrNodes.push(h('span.rmap-sumhdr', '涨 · 跌'));
          var mapRows = [h('div.rmap-hdr', hdrNodes)];

          hrGroups.forEach(function (g) {
            var hrBtn = h('button.rmap-hr', {
              type: 'button',
              title: '点击筛选 ' + g.key + ':00–' + g.key + ':59 时段(再点取消)',
              onclick: function () { toggleHour(g.key); }
            }, g.key);
            var slotNodes = [];
            for (var s = 0; s < numCols; s++) {
              var r = g.slots[s];
              if (!r) {
                slotNodes.push(h('span.rmap-empty'));
                continue;
              }
              var st = roundState(r);
              var si = streakOf[r.slug];
              var child = null, badgeEl = null;
              if (st === 'live') {
                var pct = Math.min(100, Math.max(8, Math.round((now - r.start_ts) * 100 / Math.max(1, r.end_ts - r.start_ts))));
                child = h('i.rmap-prog', { style: { width: pct + '%' } });
              } else if ((st === 'up' || st === 'down') && si && si.pos === 1) {
                badgeEl = h('span.rmap-n', { hidden: true }, String(si.len));
                child = badgeEl;
              }
              var a = bindTip(h('a.rmap-cell.' + st, {
                href: PB.link('round', r.slug),
                'aria-label': roundRangeText(r) + ' ' + stateText(r) + (si && si.len >= 2 ? ' ' + si.len + '连' : '')
              }, child), r, true);
              itemRefs.push({ el: a, r: r, si: si, badge: badgeEl });
              slotNodes.push(a);
            }
            var sumNodes = [];
            if (g.up > 0 || g.down > 0) {
              sumNodes.push(h('span.rmap-sv', h('i.rmap-dot.up'), String(g.up)));
              sumNodes.push(h('span.rmap-sv', h('i.rmap-dot.dn'), String(g.down)));
            } else if (g.tie > 0) {
              sumNodes.push(h('span.rmap-sv', h('i.rmap-dot.tie'), String(g.tie)));
              sumNodes.push(h('span.rmap-sv'));
            }
            var rowEl = h('div.rmap-row', hrBtn, slotNodes, h('div.rmap-sum', sumNodes));
            (rowByHour[g.key] = rowByHour[g.key] || []).push(rowEl);
            mapRows.push(rowEl);
          });

          gridEl = h('div.rmap', mapRows);
          gridEl.style.setProperty('--rm-cols', String(numCols));
          mapWrap = gridEl;
        } else {
          var pillsCls = rounds.length <= 8 ? '.few' : '';
          gridEl = h('div.round-pills' + pillsCls, rounds.map(function (r) {
            var st = roundState(r);
            var si = streakOf[r.slug];
            var badgeEl = ((st === 'up' || st === 'down') && si && si.pos === 1)
              ? h('span.rmap-n', { hidden: true }, String(si.len))
              : null;
            var span = r.end_ts - r.start_ts;
            var tLabel = span > 3600 ? fmt.range(r.start_ts, r.end_ts) : fmt.time(r.start_ts);
            var metaParts = [];
            var vt = volText(r, true);
            if (vt) metaParts.push(vt);
            if (r.fetched) metaParts.push(fmt.int(r.traders) + ' 人');
            var a = bindTip(h('a.rpill.' + st, { href: PB.link('round', r.slug) },
              h('div.rpill-top', h('span.rpill-time', badgeEl, tLabel), stateTag(r)),
              h('div.rpill-meta', h('span', metaParts.length ? metaParts.join(' · ') : (st === 'future' ? '未开盘' : '暂无成交')))), r);
            itemRefs.push({ el: a, r: r, si: si, badge: badgeEl });
            return a;
          }));
          mapWrap = gridEl;
        }

        chartWrap = h('div.rmap-chart', { hidden: mapView !== 'chart' });
        mapWrap.hidden = mapView !== 'map';

        rmapNoteEl = h('div.rmap-note');
        rmapHintEl = h('span.rmap-hint');
        var legItems = [
          h('span.rmap-li', h('i.rmap-sw.up'), 'Up 赢 ' + d.up),
          h('span.rmap-li', h('i.rmap-sw.dn'), 'Down 赢 ' + d.down),
          h('span.rmap-li', h('i.rmap-sw.tie'), '平局 ' + (d.ties || 0)),
          h('span.rmap-li', h('i.rmap-sw.live'), '正在进行')
        ];
        if (waitCount > 0) legItems.push(h('span.rmap-li', h('i.rmap-sw.wait'), '等结算 ' + waitCount));
        var foot = h('div.rmap-foot',
          rounds.length > 1 ? rmapNoteEl : null,
          h('div.rmap-bar', h('div.rmap-leg', legItems), rmapHintEl));

        el.appendChild(ui.card('轮次地图', [mapWrap, chartWrap, foot], cardCtrl));
        syncMarks();
      }

      // ---------- 轮次明细表卡片 ----------
      var tableBox = h('div');
      var filterStat = h('span.filter-stat.muted');
      var chipSlot = h('span');
      var lastFiltered = [];
      var roundCols = [
        { label: '开盘', key: 't', num: false, get: function (r) { return r.start_ts; }, cell: function (r) {
          var subPartsM = [];
          if (r.fetched) subPartsM.push(fmt.int(r.traders) + ' 地址');
          if (r.pre_volume > 0) subPartsM.push('盘前 ' + fmt.compact(r.pre_volume));
          if (r.best) subPartsM.push('最赚 ' + fmt.signed(r.best.pnl));
          return h('div',
            h('a.round-time', { href: PB.link('round', r.slug) }, roundRangeText(r)),
            subPartsM.length ? h('div.show-s.rsub', subPartsM.join(' · ')) : null);
        } },
        { label: '结果', key: 'w', cell: function (r) {
          var si = streakOf[r.slug];
          if (si && isRunMarked(si.run)) {
            return h('span.nw', stateTag(r), h('button.st-badge.' + (si.side === 'Up' ? 'up' : 'down'), {
              type: 'button',
              title: (si.side === 'Up' ? '连涨 ' : '连跌 ') + si.len + ' 轮 (第 ' + si.pos + '/' + si.len + ' 轮, ' + fmt.time(si.run.start_ts) + '–' + fmt.time(si.run.end_ts) + ')，点击筛选此次连涨跌',
              onclick: function (e) { e.stopPropagation(); selectRun(si.runId); }
            }, si.pos + '/' + si.len), flawTag(r.flaw));
          }
          return h('span.nw', stateTag(r), flawTag(r.flaw));
        } },
        { label: '成交额', key: 'v', num: true, get: function (r) { return r.taker_volume; }, cell: function (r) {
          var v = r.taker_volume;
          if (v == null) return h('span.muted.nw', { title: '还没统计好, 只有 Polymarket 给的成交份数' }, volText(r, true) || '–');
          var pct = maxVol > 0 ? Math.min(100, Math.max(0, v * 100 / maxVol)) : 0;
          return h('span.nw',
            fmt.money(v, 0),
            maxVol > 0 ? h('span.sharebar.hide-s', { title: '相对当日最高轮次(' + fmt.money(maxVol, 0) + ')的比例: ' + Math.round(pct) + '%' },
              v > 0 ? h('i', { style: { width: pct.toFixed(1) + '%' } }) : null) : null);
        }, tip: '按吃单那一边算(每笔撮合只算一次), 金额 = 份数 × 成交价; 还没统计好的轮次写的是成交份数。右侧小条按当日最高的一轮缩放' },
        { label: '盘前成交', key: 'pre', num: true, get: function (r) { return r.pre_volume; }, cell: function (r) {
          if (r.pre_volume == null) return h('span.muted', '–');
          if (!(r.pre_volume > 0)) return h('span.muted', '0');
          return h('span', { title: '占这一轮成交的 ' + ui.prePct(r.pre_volume, r.taker_volume) + '(按吃单那一边算, 这一轮共 ' + fmt.money(r.taker_volume, 0) + ' USDC)' }, fmt.money(r.pre_volume, 0));
        }, cls: 'hide-s',
          tip: '开盘前成交的金额(和成交额一样按吃单那一边算), 鼠标停上去看占这一轮成交额的比例; 还没统计好的轮次是 –' },
        { label: '成交份数', key: 'sh', num: true, get: function (r) { return r.shares; }, cell: function (r) { return r.shares == null ? h('span.muted', '–') : fmt.shares(r.shares); }, cls: 'hide-m',
          tip: 'Polymarket 给的数, 它网站上的成交量也是这个口径(一份按 1 美元算), 所以比实际成交的金额大' },
        { label: '地址', key: 'n', num: true, get: function (r) { return r.fetched ? r.traders : null; }, cell: function (r) { return r.fetched ? fmt.int(r.traders) : h('span.muted', '–'); }, cls: 'hide-s' },
        { label: '赚得最多', key: 'b', get: function (r) { return r.best ? r.best.pnl : null; }, cell: function (r) { return r.best ? h('div.duo', ui.who(r.best.who[0], r.best.who[1]), ui.money(r.best.pnl)) : h('span.muted', '–'); }, cls: 'hide-s' },
        { label: '亏得最多', key: 'l', num: false, get: function (r) { return r.worst ? r.worst.pnl : null; }, cell: function (r) { return r.worst ? h('div.duo', ui.who(r.worst.who[0], r.worst.who[1]), ui.money(r.worst.pnl)) : h('span.muted', '–'); }, cls: 'hide-m' }
      ];

      function mkResSeg() {
        var base = showFut ? rounds : started;
        var cAll = base.length, cUp = 0, cDn = 0, cTie = 0, cSet = 0;
        base.forEach(function (r) {
          if (r.winner === 'Up') cUp++;
          else if (r.winner === 'Down') cDn++;
          else if (r.winner === '平') cTie++;
          if (r.winner) cSet++;
        });
        var opts = [
          ['', '全部 (' + cAll + ')'],
          ['up', '▲ Up (' + cUp + ')'],
          ['down', '▼ Down (' + cDn + ')']
        ];
        if (cTie > 0 || resFilter === 'tie') opts.push(['tie', '平 (' + cTie + ')']);
        if (cSet < cAll || resFilter === 'settled') opts.push(['settled', '已结算 (' + cSet + ')']);
        return ui.seg(opts, resFilter, function (v) {
          resFilter = v;
          pickRun(0);
          PB.setParams({ rf: v });
          refreshResSeg();
          syncVisualFilter();
          drawTable();
        });
      }
      var resSeg = mkResSeg();
      function refreshResSeg() {
        var n = mkResSeg();
        resSeg.replaceWith(n);
        resSeg = n;
      }

      hourSel = hourKeys.length > 1 ? h('select', {
        'aria-label': '按小时筛选',
        onchange: function () { applyHourSelection(hourSel.value); }
      }, [h('option', { value: '', selected: !hourFilter }, '全部时段')].concat(hourKeys.map(function (hk) {
        return h('option', { value: hk, selected: hk === hourFilter }, hk + ':00 – ' + hk + ':59 (' + hrByKey[hk] + ')');
      }))) : null;

      // 打字时等停下 200 毫秒再筛; 那时页面已经换掉了就不做(不然会把 q 写进下一页的地址栏)
      var searchTimer = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(searchTimer); });
      var searchInput = h('input.search', {
        type: 'search',
        placeholder: '搜时间(如 14:30) / 赢家或输家地址、昵称',
        value: searchQ,
        oninput: function () {
          clearTimeout(searchTimer);
          searchTimer = setTimeout(function () {
            if (!el.isConnected) return;
            searchQ = searchInput.value.trim();
            PB.setParams({ q: searchQ });
            drawTable();
          }, 200);
        }
      });

      var resetBtn = h('button.small', {
        type: 'button',
        onclick: function () {
          clearTimeout(searchTimer);
          resFilter = '';
          hourFilter = '';
          searchQ = '';
          pickRun(0);
          searchInput.value = '';
          if (hourSel) hourSel.value = '';
          PB.setParams({ rf: '', h: '', q: '' });
          refreshResSeg();
          syncVisualFilter();
          drawTable();
        }
      }, '清除筛选');

      var csvBtn = h('button.small', {
        type: 'button',
        onclick: function () {
          if (!lastFiltered.length) return;
          var hdr = ['开盘', '收盘', '结果', '连涨跌', '成交额(USDC)', '盘前成交(USDC)', '成交份数', '地址数', '赚得最多的地址', '他的名字', '最赚盈亏', '亏得最多的地址', '他的名字', '最亏盈亏', 'slug'];
          var full = function (ts) { return PB.dayOf(ts) + ' ' + fmt.time(ts); };
          var rowsOut = lastFiltered.map(function (r) {
            var si = streakOf[r.slug];
            var stLabel = si && si.len >= 2 ? ((si.side === 'Up' ? '连涨 ' : '连跌 ') + si.pos + '/' + si.len) : '';
            return [
              full(r.start_ts),
              full(r.end_ts),
              r.winner || (r.start_ts > now ? '未开盘' : r.end_ts > now ? '进行中' : '等结算'),
              stLabel,
              r.taker_volume == null ? '' : r.taker_volume,
              r.pre_volume == null ? '' : r.pre_volume,
              r.shares == null ? '' : r.shares,
              r.fetched ? r.traders : '',
              r.best ? r.best.who[0] : '',
              r.best ? ui.displayName(r.best.who[0], r.best.who[1]) : '',
              r.best ? r.best.pnl : '',
              r.worst ? r.worst.who[0] : '',
              r.worst ? ui.displayName(r.worst.who[0], r.worst.who[1]) : '',
              r.worst ? r.worst.pnl : '',
              r.slug
            ];
          });
          var part = lastFiltered.length < (showFut ? rounds : started).length;
          ui.downloadCsv('rounds-' + ctx.market + '-' + day + (part ? '-filtered' : '') + '.csv', [hdr].concat(rowsOut),
            'Polymarket ' + ui.marketLabel(ctx.market) + ' 轮次 ' + day + ' (时区 ' + PB.meta.tz + '); 已统计 ' + fetchedVolCount + ' / ' + rounds.length + ' 轮; ' + full(Date.now() / 1000) + ' 导出'
            + (part ? '; 只有筛出的 ' + lastFiltered.length + ' 轮' : ''));
          PB.toast('已导出 ' + rowsOut.length + ' 轮');
        }
      }, '导出 CSV');

      function drawTable() {
        tableBox.innerHTML = '';
        var base = showFut ? rounds : started;
        var qLow = searchQ.toLowerCase();
        var list = base.filter(function (r) {
          if (!matchesRes(r)) return false;
          if (!matchesStreak(r)) return false;
          if (hourFilter && hourKeyOf(r) !== hourFilter) return false;
          if (qLow && !matchesSearch(r, qLow)) return false;
          return true;
        }).slice().reverse();
        lastFiltered = list;
        csvBtn.disabled = !list.length;
        var hasFilter = !!(resFilter || hourFilter || searchQ || selectedRunId);
        resetBtn.hidden = !hasFilter;
        filterStat.textContent = hasFilter
          ? '筛出 ' + list.length + ' / ' + base.length + ' 轮'
          : '共 ' + base.length + ' 轮' + (!showFut && future.length ? ' (已隐藏 ' + future.length + ' 轮未开盘)' : '');
        chipSlot.innerHTML = '';
        if (hourFilter) {
          chipSlot.appendChild(h('button.fchip', {
            type: 'button',
            title: '点击清除时段筛选',
            onclick: function () { toggleHour(hourFilter); }
          }, '时段 ' + hourFilter + ':00–' + hourFilter + ':59 ✕'));
        }
        if (selectedRunId && runById[selectedRunId]) {
          var selR = runById[selectedRunId];
          chipSlot.appendChild(h('button.fchip', {
            type: 'button',
            title: '点击清除该连涨跌筛选',
            onclick: function () { selectRun(selectedRunId); }
          }, (selR.side === 'Up' ? '▲ 连涨 ' : '▼ 连跌 ') + selR.len + ' 轮 (' + fmt.time(selR.start_ts) + '–' + fmt.time(selR.end_ts) + ') ✕'));
        }
        var emptyMsg = hasFilter
          ? '没有符合当前筛选条件的轮次'
          : (!showFut && future.length
            ? '今天还没有已开盘的轮次(还有 ' + future.length + ' 轮未开盘, 点右上角可查看)'
            : noRounds(ctx.market, d.progress) || '这一天还没有轮次(或者还在列)');
        if (!rounds.length) emptyMsg = ui.otherDays(ctx, emptyMsg, true);
        tableBox.appendChild(ui.table(roundCols, list, {
          id: 'rounds',
          limit: 300,
          sortKey: 't',
          rowClick: function (r) { PB.go('round', r.slug); },
          rowClass: function (r) {
            var st = roundState(r);
            if (st === 'up') return '.row-up';
            if (st === 'down') return '.row-down';
            if (st === 'tie') return '.row-tie';
            if (st === 'live') return '.row-live';
            if (st === 'wait') return '.row-wait';
            if (st === 'future') return '.dim';
            return '';
          },
          empty: emptyMsg
        }));
      }

      var tableToolbar = rounds.length ? h('div.toolbar', resSeg, hourSel, searchInput, chipSlot, resetBtn) : null;
      syncVisualFilter();
      drawTable();
      el.appendChild(ui.card('轮次明细', [tableToolbar, tableBox], h('div.headbtns', filterStat, csvBtn)));

      // 看当天时, 临近下一轮开盘/收盘边界自动刷新一次状态标签(进行中 / 等结算); 正忙着(打字、刚点过、开着弹窗)就过几秒再看
      if (day === PB.meta.today) {
        var nextEdge = Infinity;
        rounds.forEach(function (r) {
          if (r.start_ts > now && r.start_ts < nextEdge) nextEdge = r.start_ts;
          if (r.end_ts > now && r.end_ts < nextEdge) nextEdge = r.end_ts;
        });
        if (isFinite(nextEdge)) {
          var waitMs = Math.min(3600000, Math.max(2000, Math.ceil((nextEdge - now + 1) * 1000)));
          var edgeTimer = null;
          function scheduleEdge(ms) {
            edgeTimer = setTimeout(function () {
              if (!el.isConnected) return;
              if (PB.busy()) { scheduleEdge(5000); return; }
              PB.refresh(true);
            }, ms);
          }
          scheduleEdge(waitMs);
          if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(edgeTimer); });
        }
      }
    }
  };

  // ---------- 单轮 ----------
  function relTime(ts, start) {
    return fmt.rel(ts - start);
  }
  views.round = {
    title: '单轮复盘',
    // 几秒后页面自己再取一次(0 = 不用, app.js 按这个来): 没结算、没进缓存的一直在变。
    // 快开盘到收盘后半小时勤一点; 一天一轮的成交多、变得慢, 只在快收盘时才勤。没对上的后台收盘后 3 天内还会再查
    every: function (d) {
      var r = d && d.round;
      if (!r || PB.meta.offline) return 0;
      var now = Date.now() / 1000;
      if (r.winner && r.fetched) return r.flaw && now - r.end_ts < 3 * 86400 ? 120 : 0;
      var near = now > r.end_ts - Math.min(r.end_ts - r.start_ts + 60, 3600) && now < r.end_ts + 1800;
      return near ? 15 : 60;
    },
    load: function (ctx) {
      if (!ctx.arg) return Promise.resolve(null);
      return PB.api('/api/round?' + PB.qs({ slug: ctx.arg }), { signal: ctx.signal }).catch(function (e) {
        if (!PB.badAsk(e)) throw e;
        return { error: e.message };
      });
    },
    render: function (ctx, d, el) {
      if (d && d.error) {
        el.appendChild(ui.card('无法打开这一轮', h('div.prose',
          ui.error(d.error),
          h('div.headbtns',
            // 直接打开的(收藏、别人发的链接)没有上一页可回
            history.state && history.state.from ? h('button', { type: 'button', onclick: function () { history.back(); } }, '← 返回上一页') : null,
            h('a.button.primary', { href: PB.link('rounds') }, '前往轮次复盘')))));
        return;
      }
      if (!ctx.arg || !d) {
        el.appendChild(ui.card('单轮复盘', h('div.prose',
          h('p', '还没有选择具体的轮次。请先到轮次复盘里点选一轮查看。'),
          h('p', h('a.button.primary', { href: PB.link('rounds') }, '前往轮次复盘')))));
        return;
      }
      var r = d.round, names = d.names || {};
      if (d.remarks) Object.assign(PB.remarks, d.remarks);
      var mk = r.market;
      if (mk !== ctx.market && PB.hasMarket(mk)) PB.setMarketQuiet(mk);
      PB.setDayQuiet(PB.dayOf(r.start_ts));
      var trades = d.trades;   // [ts, wallet, buy, outcome, size, price, counterparties]
      var now = Date.now() / 1000;
      // 挨着的轮次由服务器给(股票、股指只在交易时段开, 日涨跌跳过周末、节假日, 不能简单地加减一轮); 缓存里没有就是 null
      var prevSlug = d.prev || null;
      var nextSlug = d.next || null;
      var nav = PB.roundNav = { prev: prevSlug, next: nextSlug };
      // 从缓存直接重画时, 旧页的清理在新页画完之后才跑: 只清自己设的, 不要把新页的 ←/→ 清掉
      if (PB.onCleanup) PB.onCleanup(function () { if (PB.roundNav === nav) PB.roundNav = null; });
      var focusWallet = (ctx.params.a || '').trim().toLowerCase();
      // 上一轮 / 下一轮按钮: 没有就不能点; 正在聚焦某个地址的, 跳过去接着聚焦它
      function navTo(slug, text, key, none) {
        return slug ? h('button', { type: 'button', title: '快捷键 ' + key, onclick: function () { PB.go('round', slug, focusWallet ? { a: focusWallet } : {}); } }, text)
          : h('button', { type: 'button', disabled: true, title: none }, text);
      }
      function involvesWallet(t, w) {
        if (!w) return false;
        if (t[1] === w) return true;
        var cps = t[6] || [];
        for (var i = 0; i < cps.length; i++) if (cps[i][0] === w) return true;
        return false;
      }
      // 把一轮逐笔成交展开成聚焦地址的第一视角(吃单 + 被吃到的每一笔挂单, 不再折叠隐藏)
      function focusRowsOf(src, w) {
        var out = [];
        if (!w) return out;
        src.forEach(function (t) {
          if (t[1] === w) {
            out.push({ ts: t[0], taker: true, buy: t[2], outcome: t[3], size: t[4], price: t[5], usd: t[4] * t[5], cps: t[6] || [] });
          }
          var cps = t[6] || [];
          for (var i = 0; i < cps.length; i++) {
            var c = cps[i];
            if (c[0] === w) {
              out.push({ ts: t[0], taker: false, buy: c[1], outcome: c[2], size: c[3], price: c[4], usd: c[3] * c[4], cp: [t[1], t[2], t[3], t[4], t[5]] });
            }
          }
        });
        return out;
      }
      var status = r.winner ? winnerTag(r.winner) : (r.end_ts > now ? (r.start_ts > now ? h('span.tag.flat', '还没开盘') : h('span.tag.live', '进行中')) : winnerTag(null));
      var rDay = PB.dayOf(r.start_ts);
      var roundsDayEnd = PB.meta && PB.meta.today && rDay > PB.meta.today ? PB.meta.today : rDay;
      el.appendChild(h('div.pagehead',
        h('h2', ui.marketLabel(mk) + ' · ' + fmt.range(r.start_ts, r.end_ts, true), ' ', status),
        h('div.pagesub', r.title, ' · ', h('a', { href: 'https://polymarket.com/event/' + r.slug, target: '_blank', rel: 'noopener' }, '在 Polymarket 上看 ↗')),
        h('div.headbtns',
          navTo(prevSlug, '← 上一轮', '←', '没有更早的轮次'),
          navTo(nextSlug, '下一轮 →', '→', '已是最新可用轮次'),
          h('span.btn-sep'),
          h('a.button', { href: PB.link('rounds', '', { end: roundsDayEnd }) }, '这一天的轮次'))));
      var vol = trades.reduce(function (a, t) { return a + t[4] * t[5]; }, 0);
      var pre = trades.filter(function (t) { return t[0] < r.start_ts; });
      var preVol = pre.reduce(function (a, t) { return a + t[4] * t[5]; }, 0);
      // 离线模式缓存里没有逐笔成交: 成交额不是 0, 是看不到
      var noTape = !!d.tape_missing;
      el.appendChild(h('div.stats',
        ui.stat('吃单成交额', noTape ? '–' : fmt.money(vol, 0), noTape ? '缓存里没有逐笔成交' : fmt.int(trades.length) + ' 笔吃单(每笔只算一次)'),
        ui.stat('参与地址', fmt.int(Math.max(d.traders || 0, d.participants.length))),
        ui.stat('盘前成交额', noTape ? '–' : fmt.money(preVol, 0), noTape ? '缓存里没有逐笔成交' : fmt.int(pre.length) + ' 笔 · 占成交额 ' + ui.prePct(preVol, vol)),
        ui.stat('费率', r.fee_rate ? String(r.fee_rate) : '免手续费', '吃单手续费 = 份数 × 费率 × p × (1 − p)')));
      if (noTape) {
        el.appendChild(h('div.progress', h('span', '离线模式只看缓存: 这一轮的逐笔成交缓存里没有(还没统计完, 或者是老版本的缓存), 所以成交额、价格走势和逐笔成交都看不到; 联网运行看板就能看到。')));
      }
      if (r.flaw) {
        el.appendChild(h('div.progress', h('span.flawtext', { title: FLAW_TIP }, '这一轮的成交没对上: ' + r.flaw + '。下面的数字可能不准; 后台会隔一阵再查, 对上了会自己更新。')));
      }
      if (d.live_flaw) {
        el.appendChild(h('div.progress', h('span.flawtext', { title: FLAW_TIP }, '现拉的成交还没对上: ' + d.live_flaw + '。' + (r.end_ts > now ? '正在交易的轮次常有, ' : '刚收盘时常有, ') + '页面会自己更新')));
      }
      var focusBarSlot = h('div');
      el.appendChild(focusBarSlot);
      function drawFocusBar() {
        focusBarSlot.innerHTML = '';
        if (!focusWallet) return;
        var fRows = focusRowsOf(trades, focusWallet);
        var nTk = fRows.filter(function (x) { return x.taker; }).length;
        var nMk = fRows.length - nTk;
        var fp = d.participants.filter(function (p) { return p.wallet === focusWallet; })[0];
        var summaryNodes = [];
        if (fp) {
          summaryNodes.push(' · 本轮盈亏 ');
          summaryNodes.push(fp.pnl == null ? h('span.muted', '未结算') : ui.money(fp.pnl));
          summaryNodes.push(' · 挂单 ' + fmt.pct(fp.maker, fp.maker + fp.taker));
        }
        focusBarSlot.appendChild(h('div.focusbar',
          h('span', '正在以第一视角查看 ', ui.who(focusWallet, names[focusWallet]),
            ' (', h('b', fmt.int(fRows.length) + ' 笔'),
            fRows.length ? '：吃单 ' + nTk + ' · 挂单 ' + nMk : '',
            '，下方逐笔已置顶且按它的方向/价格展示)', summaryNodes),
          h('span.grow'),
          h('a.small.button.primary', { href: PB.link('address', focusWallet), onclick: ui.backOr(function (from) { return from.indexOf('#/address/' + focusWallet) === 0; }) }, '← 返回地址'),
          r.fetched ? h('a.small.button', { href: PB.link('versus', focusWallet, { params: { r: r.slug } }) }, '这一轮对手方') : null,
          h('button.small', { type: 'button', onclick: function () { setFocus(''); } }, '查看全部成交')));
      }
      // Up 的成交价走势: 有较早盘前成交时默认只看盘中窗口, 可切回含盘前全部
      var drawPrice = function () {};
      if (trades.length) {
        var dur = Math.max(60, r.end_ts - r.start_ts);
        var pad = Math.max(120, Math.round(dur * 0.35));
        var cutoff = r.start_ts - pad;
        var earlyPre = trades.filter(function (t) { return t[0] < cutoff; });
        var liveTrades = trades.filter(function (t) { return t[0] >= cutoff && t[0] <= r.end_ts + 60; });
        var hasEarly = earlyPre.length > 0 && liveTrades.length > 0;
        var chartMode = hasEarly && ctx.params.cm !== 'all' ? 'live' : 'all';
        var priceBox = h('div');
        var preNote = h('span.muted.small');
        function sampleIdx(arr, maxDots, fw) {
          var keep = Object.create(null);
          keep[0] = true;
          keep[arr.length - 1] = true;
          if (fw) {
            for (var fi = 0; fi < arr.length; fi++) {
              if (involvesWallet(arr[fi], fw)) keep[fi] = true;
            }
          }
          var top = arr.map(function (t, i) { return [i, t[4] * t[5]]; })
            .sort(function (a, b) { return b[1] - a[1]; });
          for (var ti = 0; ti < top.length && ti < 60; ti++) keep[top[ti][0]] = true;
          var count = Object.keys(keep).length;
          var slots = Math.max(2, maxDots - count);
          var step = (arr.length - 1) / Math.max(1, slots - 1);
          for (var k = 0; k < slots && count < maxDots; k++) {
            var idx = Math.round(k * step);
            if (!keep[idx]) { keep[idx] = true; count++; }
          }
          return Object.keys(keep).map(Number).sort(function (a, b) { return a - b; });
        }
        drawPrice = function () {
          priceBox.innerHTML = '';
          var shown = chartMode === 'live' ? liveTrades : trades;
          var dotIdxs = shown.length > 600 ? sampleIdx(shown, 500, focusWallet) : null;
          var pts = shown.map(function (t) {
            var up = t[3] === 0 ? t[5] : 1 - t[5];
            return { x: t[0], y: up, tip: [fmt.time(t[0], false, true) + ' (' + relTime(t[0], r.start_ts) + ')', '折合 Up ' + fmt.price(up), (t[2] ? '买 ' : '卖 ') + (t[3] === 0 ? 'Up ' : 'Down ') + fmt.shares(t[4]) + ' 份 @' + fmt.price(t[5])] };
          });
          var dotSrc = dotIdxs ? dotIdxs.map(function (i) { return shown[i]; }) : shown;
          var normalDots = [], hlDots = [];
          dotSrc.forEach(function (t) {
            var up = t[3] === 0 ? t[5] : 1 - t[5];
            var baseR = Math.min(6, 1.5 + Math.sqrt(t[4] * t[5]) / 6);
            var hit = focusWallet && involvesWallet(t, focusWallet);
            var cls = (t[3] === 0 ? 'up' : 'down') + (focusWallet ? (hit ? ' hl' : ' dim') : '');
            var tipLines;
            if (hit && t[1] !== focusWallet) {
              var mine = (t[6] || []).filter(function (c) { return c[0] === focusWallet; });
              var m0 = mine[0];
              tipLines = [
                fmt.time(t[0], false, true) + ' (' + relTime(t[0], r.start_ts) + ')',
                (ui.displayName(focusWallet, names[focusWallet]) || fmt.addr(focusWallet)) + ' [挂单被吃]',
                m0 ? ((m0[1] ? '买 ' : '卖 ') + (m0[2] === 0 ? 'Up ' : 'Down ') + fmt.shares(m0[3]) + ' 份 @' + fmt.price(m0[4])) : '',
                '折合 Up ' + fmt.price(up)
              ].filter(Boolean);
            } else {
              tipLines = [
                fmt.time(t[0], false, true) + ' (' + relTime(t[0], r.start_ts) + ')',
                (ui.displayName(t[1], names[t[1]]) || fmt.addr(t[1])) + (hit ? ' [吃单]' : ''),
                (t[2] ? '买 ' : '卖 ') + (t[3] === 0 ? 'Up ' : 'Down ') + fmt.shares(t[4]) + ' 份 @' + fmt.price(t[5]),
                '折合 Up ' + fmt.price(up)
              ];
            }
            var dot = {
              x: t[0], y: up, r: hit ? Math.max(4.5, baseR + 1.5) : baseR, cls: cls,
              tip: tipLines
            };
            if (hit) hlDots.push(dot); else normalDots.push(dot);
          });
          var noteParts = [];
          if (hasEarly) noteParts.push(chartMode === 'live' ? '盘前 ' + pre.length + ' 笔 (已隐藏 ' + earlyPre.length + ' 笔早期)' : '盘前共 ' + pre.length + ' 笔');
          if (dotIdxs) noteParts.push('散点已抽样 ' + dotIdxs.length + ' / ' + shown.length + ' 笔');
          if (focusWallet) noteParts.push('已高亮 ' + hlDots.length + ' 笔');
          preNote.textContent = noteParts.join(' · ');
          var dots = normalDots.concat(hlDots);
          var x0 = chartMode === 'live' ? Math.min(r.start_ts, shown[0][0]) : Math.min(r.start_ts, trades[0][0]);
          var x1 = chartMode === 'live' ? Math.max(r.end_ts, shown[shown.length - 1][0]) : Math.max(r.end_ts, trades[trades.length - 1][0]);
          var crossDay = PB.dayOf(r.start_ts) !== PB.dayOf(r.end_ts - 1);
          var xt = [
            { x: r.start_ts, label: '开盘 ' + fmt.time(r.start_ts, crossDay), mark: true },
            { x: r.end_ts, label: '收盘 ' + fmt.time(r.end_ts, crossDay), mark: true }
          ];
          priceBox.appendChild(charts.line(pts, { height: 240, min: 0, max: 1, x0: x0, x1: x1, ticks: [0, 0.25, 0.5, 0.75, 1], yfmt: function (v) { return Math.round(v * 100) + '¢'; }, xticks: xt, dots: dots, cls: 'price', step: true }));
        };
        drawPrice();
        var priceExtra = preNote;
        if (hasEarly) {
          var mkPriceSeg = function () {
            return ui.seg([['live', '盘中走势'], ['all', '含盘前全部']], chartMode, function (v) {
              chartMode = v;
              PB.setParams({ cm: v === 'all' ? 'all' : '' });
              var n = mkPriceSeg(); pSeg.replaceWith(n); pSeg = n;
              drawPrice();
            });
          };
          var pSeg = mkPriceSeg();
          priceExtra = h('span.chartctrl', preNote, pSeg);
        }
        el.appendChild(ui.card('成交价走势 (按 Up 折算; 蓝点是 Up 的成交, 橙点是 Down 的)', priceBox, priceExtra));
      }
      // 参与的地址(支持搜索 + 结算后按盈亏筛选 + 一键聚焦看它的成交)
      // 下面几个筛选都写进地址栏: 页面自己刷新、点进地址再返回时还在
      var parts = d.participants;
      var unlisted = Math.max(0, (d.traders || 0) - parts.length);   // 人太多时服务器只给两头
      var partSearch = h('input.search', { type: 'search', placeholder: '搜地址 / 备注名 / 昵称', value: ctx.params.pq || '' });
      var pf = r.winner && /^(win|loss)$/.test(ctx.params.pf || '') ? ctx.params.pf : '';
      var partStat = h('span.filter-stat.muted');
      var partsBox = h('div');
      var partCols = [
        { label: '地址', key: 'who', cell: function (p) { return ui.who(p.wallet, p.name); } },
        { label: 'Up 买 / 卖', key: 'u', cls: 'hide-s', cell: function (p) { return sideCell(p.up_buy, p.up_sell); } },
        { label: 'Down 买 / 卖', key: 'dn', cls: 'hide-s', cell: function (p) { return sideCell(p.down_buy, p.down_sell); } },
        { label: '结算时持有', key: 'net', cls: 'hide-m', cell: function (p) { return netCell(p.up_net, p.down_net); } },
        { label: '成交额', key: 'v', num: true, get: function (p) { return p.maker + p.taker; }, cell: function (p) { return fmt.money(p.maker + p.taker, 0); } },
        { label: '盘前成交', key: 'pre', num: true, cls: 'hide-m', tip: ui.preTip + '(这个地址: 挂单 + 吃单)', get: function (p) { return p.pre_volume; }, cell: function (p) { return ui.preCell(p.pre_volume, p.maker + p.taker); } },
        { label: '挂单占比', key: 'mk', num: true, cls: 'hide-m', get: function (p) { return p.maker / Math.max(1e-9, p.maker + p.taker); }, cell: function (p) { return fmt.pct(p.maker, p.maker + p.taker); } },
        { label: '首笔', key: 'f', num: true, cls: 'hide-m', get: function (p) { return p.first_ts; }, cell: function (p) { return h('span', { title: fmt.time(p.first_ts, true, true) }, relTime(p.first_ts, r.start_ts)); } },
        { label: '盈亏', key: 'p', num: true, get: function (p) { return p.pnl; }, cell: function (p) { return p.pnl == null ? h('span.muted', '未结算') : ui.money(p.pnl); } },
        { label: '操作', key: 'vs', cell: function (p) {
          var isCur = focusWallet === p.wallet;
          return h('span.actbtns',
            h('button.small' + (isCur ? '.primary' : ''), { type: 'button', title: isCur ? '点击取消聚焦' : '高亮它在走势图和逐笔成交里的位置', onclick: function (e) {
              e.stopPropagation();
              setFocus(isCur ? '' : p.wallet, !isCur);
            } }, isCur ? '已聚焦' : '看成交'),
            r.fetched ? h('a.small.button.hide-s', { href: PB.link('versus', p.wallet, { params: { r: r.slug } }) }, '对手方') : null);
        } }
      ];
      function drawParts() {
        var q = partSearch.value.trim().toLowerCase();
        var filtered = parts.filter(function (p) {
          if (pf === 'win' && !(p.pnl > 0)) return false;
          if (pf === 'loss' && !(p.pnl < 0)) return false;
          if (!q) return true;
          var nm = ((PB.remarks[p.wallet] || '') + ' ' + (p.name || '')).toLowerCase();
          return p.wallet.indexOf(q) >= 0 || nm.indexOf(q) >= 0;
        });
        var active = !!(q || pf);
        partStat.textContent = active ? '筛出 ' + fmt.int(filtered.length) + ' / ' + fmt.int(parts.length) : '';
        partStat.hidden = !active;
        partsBox.innerHTML = '';
        partsBox.appendChild(ui.table(partCols, filtered, { id: 'parts', limit: 100, sortKey: r.winner ? 'p' : 'v', rowClick: function (p) { PB.go('address', p.wallet); }, empty: '没有符合条件的地址' }));
      }
      var partTimer = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(partTimer); });
      partSearch.addEventListener('input', function () { clearTimeout(partTimer); partTimer = setTimeout(function () {
        if (!el.isConnected) return;
        PB.setParams({ pq: partSearch.value.trim() });
        drawParts();
      }, 200); });
      var pfSeg = null;
      if (r.winner) {
        var mkPfSeg = function () {
          return ui.seg([['', '全部'], ['win', '盈利'], ['loss', '亏损']], pf, function (v) {
            pf = v;
            PB.setParams({ pf: v });
            var n = mkPfSeg(); pfSeg.replaceWith(n); pfSeg = n;
            drawParts();
          });
        };
        pfSeg = mkPfSeg();
      }
      // 逐笔(聚焦地址时切到该地址第一视角并自动置顶; 未聚焦时展示全轮吃单一方与对手挂单)
      var list = trades.slice().reverse();
      var tradeSearch = h('input.search', { type: 'search', placeholder: '搜对手或吃单地址 / 备注名 / 昵称', value: ctx.params.tq || '' });
      var tradeSide = /^(bu|su|bd|sd)$/.test(ctx.params.ts || '') ? ctx.params.ts : '';
      var preOnlyBox = h('label.check', h('input', { type: 'checkbox', checked: ctx.params.po === '1' && pre.length > 0 }), '仅盘前');
      var tradeStat = h('span.filter-stat.muted');
      var tradesTitle = h('span');
      var tradesBox = h('div');
      // 手机上"对手"那一列收起来了: 写在下面一行
      function cpLine(cps) {
        var seen = Object.create(null), who = (cps || []).map(function (c) { return c[0]; }).filter(function (w) { var had = seen[w]; seen[w] = true; return !had; });
        return who.length ? h('div.show-s.rsub', '对手 ' + (ui.displayName(who[0], names[who[0]]) || fmt.addr(who[0])) + (who.length > 1 ? ' 等 ' + who.length + ' 个' : '')) : null;
      }
      function renderCpRow(c) {
        return h('div', ui.who(c[0], names[c[0]]), h('small.muted', ' ' + (c[1] ? '买' : '卖') + (c[2] === 0 ? ' Up ' : ' Down ') + fmt.shares(c[3]) + ' @' + fmt.price(c[4])));
      }
      var tradeCols = [
        { label: '时间', key: 't', num: true, get: function (t) { return t[0]; }, cell: function (t) { return h('span.nw', { title: fmt.time(t[0], true, true) }, relTime(t[0], r.start_ts)); } },
        { label: '吃单', key: 'w', cell: function (t) { return h('div', ui.who(t[1], names[t[1]]), cpLine(t[6])); } },
        { label: '方向', key: 's', cell: function (t) {
          return h('div.sidecell',
            h('span.nw', (t[2] ? '买 ' : '卖 '), h('span.tag.' + (t[3] === 0 ? 'up' : 'down'), t[3] === 0 ? 'Up' : 'Down')),
            h('div.show-s.muted.qty', fmt.shares(t[4]) + ' 份'));
        } },
        { label: '份数', key: 'n', num: true, cls: 'hide-s', get: function (t) { return t[4]; }, cell: function (t) { return fmt.shares(t[4]); } },
        { label: '价格', key: 'p', num: true, get: function (t) { return t[5]; }, cell: function (t) { return fmt.price(t[5]); } },
        { label: '金额', key: 'v', num: true, cls: 'hide-s', get: function (t) { return t[4] * t[5]; }, cell: function (t) { return fmt.money(t[4] * t[5]); } },
        { label: '对手(挂单)', key: 'c', cls: 'hide-s', cell: function (t) {
          var cps = t[6] || [];
          if (!cps.length) return h('span.muted', '–');
          var wrap = h('div.cps', cps.slice(0, 3).map(renderCpRow));
          if (cps.length > 3) {
            var moreBtn = h('button.cp-more', { type: 'button', onclick: function (e) {
              e.stopPropagation();
              wrap.innerHTML = '';
              cps.forEach(function (c) { wrap.appendChild(renderCpRow(c)); });
            } }, '还有 ' + (cps.length - 3) + ' 个 (点击展开)');
            wrap.appendChild(moreBtn);
          }
          return wrap;
        } }
      ];
      // 聚焦地址第一视角列: 直接显示它自己的角色(挂单/吃单)、动作(买/卖 Up/Down)、份数、价格、金额与对手
      var focusTradeCols = [
        { label: '时间', key: 't', num: true, get: function (x) { return x.ts; }, cell: function (x) { return h('span.nw', { title: fmt.time(x.ts, true, true) }, relTime(x.ts, r.start_ts)); } },
        { label: '角色', key: 'r', get: function (x) { return x.taker ? 1 : 0; }, cell: function (x) {
          return h('span.role-tag.' + (x.taker ? 'tk' : 'mk'), x.taker ? '吃单' : '挂单');
        } },
        { label: '它的动作', key: 's', cell: function (x) {
          return h('div.sidecell',
            h('span.nw', (x.buy ? '买 ' : '卖 '), h('span.tag.' + (x.outcome === 0 ? 'up' : 'down'), x.outcome === 0 ? 'Up' : 'Down')),
            h('div.show-s.muted.qty', fmt.shares(x.size) + ' 份 · ' + fmt.money(x.usd)),
            cpLine(x.cp ? [x.cp] : x.cps));
        } },
        { label: '份数', key: 'n', num: true, cls: 'hide-s', get: function (x) { return x.size; }, cell: function (x) { return fmt.shares(x.size); } },
        { label: '它的价格', key: 'p', num: true, get: function (x) { return x.price; }, cell: function (x) { return fmt.price(x.price); } },
        { label: '金额', key: 'v', num: true, cls: 'hide-s', get: function (x) { return x.usd; }, cell: function (x) { return fmt.money(x.usd); } },
        { label: '对手', key: 'c', cls: 'hide-s', cell: function (x) {
          if (x.cp) return renderCpRow(x.cp);
          var cps = x.cps || [];
          if (!cps.length) return h('span.muted', '–');
          var wrap = h('div.cps', cps.slice(0, 3).map(renderCpRow));
          if (cps.length > 3) {
            var moreBtn = h('button.cp-more', { type: 'button', onclick: function (e) {
              e.stopPropagation();
              wrap.innerHTML = '';
              cps.forEach(function (c) { wrap.appendChild(renderCpRow(c)); });
            } }, '还有 ' + (cps.length - 3) + ' 个 (点击展开)');
            wrap.appendChild(moreBtn);
          }
          return wrap;
        } }
      ];
      function matchAddr(w, q) {
        if (!w) return false;
        if (w.indexOf(q) >= 0) return true;
        var nm = ((PB.remarks[w] || '') + ' ' + (names[w] || '')).toLowerCase();
        return nm.indexOf(q) >= 0;
      }
      function drawTrades() {
        var q = tradeSearch.value.trim().toLowerCase();
        var onlyPre = preOnlyBox.firstChild.checked;
        tradesBox.innerHTML = '';
        if (focusWallet) {
          var whoLabel = ui.displayName(focusWallet, names[focusWallet]) || fmt.addr(focusWallet);
          tradesTitle.textContent = whoLabel + ' 的本轮逐笔成交 (第一视角 · 挂单与吃单均按它的方向和成交价展示)';
          var allMine = focusRowsOf(list, focusWallet);
          var filteredMine = allMine.filter(function (x) {
            if (onlyPre && x.ts >= r.start_ts) return false;
            if (tradeSide === 'bu' && !(x.buy && x.outcome === 0)) return false;
            if (tradeSide === 'su' && !(!x.buy && x.outcome === 0)) return false;
            if (tradeSide === 'bd' && !(x.buy && x.outcome === 1)) return false;
            if (tradeSide === 'sd' && !(!x.buy && x.outcome === 1)) return false;
            if (q) {
              if (x.cp) return matchAddr(x.cp[0], q);
              var cps = x.cps || [];
              for (var i = 0; i < cps.length; i++) if (matchAddr(cps[i][0], q)) return true;
              return false;
            }
            return true;
          });
          var activeF = !!(q || tradeSide || onlyPre);
          tradeStat.textContent = activeF
            ? '筛出 ' + fmt.int(filteredMine.length) + ' / ' + fmt.int(allMine.length) + ' 笔'
            : '共 ' + fmt.int(allMine.length) + ' 笔';
          tradeStat.hidden = !allMine.length && !activeF;
          tradesBox.appendChild(ui.table(focusTradeCols, filteredMine, { id: 'trades-focus', limit: 200, sortKey: 't', empty: allMine.length ? '没有符合筛选条件的成交' : (noTape ? '离线模式, 缓存里没有这一轮的逐笔成交' : '该地址在这一轮没有成交记录') }));
          return;
        }
        tradesTitle.textContent = '逐笔成交 (吃单一方; 对手是挂单的)';
        var filtered = list.filter(function (t) {
          if (onlyPre && t[0] >= r.start_ts) return false;
          if (tradeSide === 'bu' && !(t[2] && t[3] === 0)) return false;
          if (tradeSide === 'su' && !(!t[2] && t[3] === 0)) return false;
          if (tradeSide === 'bd' && !(t[2] && t[3] === 1)) return false;
          if (tradeSide === 'sd' && !(!t[2] && t[3] === 1)) return false;
          if (q) {
            if (matchAddr(t[1], q)) return true;
            var cps = t[6] || [];
            for (var i = 0; i < cps.length; i++) if (matchAddr(cps[i][0], q)) return true;
            return false;
          }
          return true;
        });
        var active = !!(q || tradeSide || onlyPre);
        tradeStat.textContent = active ? '筛出 ' + fmt.int(filtered.length) + ' / ' + fmt.int(list.length) + ' 笔' : '';
        tradeStat.hidden = !active;
        tradesBox.appendChild(ui.table(tradeCols, filtered, { id: 'trades', limit: 200, sortKey: 't', empty: active ? '没有符合条件的成交' : (noTape ? '离线模式, 缓存里没有这一轮的逐笔成交' : '这一轮还没有成交') }));
      }
      function mkTradeSideSeg() {
        return ui.seg([['', '全部'], ['bu', '买 Up'], ['su', '卖 Up'], ['bd', '买 Down'], ['sd', '卖 Down']], tradeSide, function (v) {
          tradeSide = v;
          PB.setParams({ ts: v });
          var n = mkTradeSideSeg(); tradeSideSeg.replaceWith(n); tradeSideSeg = n;
          drawTrades();
        });
      }
      var tradeSideSeg = mkTradeSideSeg();
      var partsCard = ui.card('参与的地址 (' + fmt.int(parts.length + unlisted) + ')' + (r.fetched ? '' : ' · 还没进缓存, 按现拉的成交算'),
        h('div', parts.length ? h('div.toolbar', partSearch, pfSeg, partStat) : null,
          unlisted ? h('p.muted', '人太多, 只列了' + (r.winner ? '赚得最多和亏得最多的各 ' + fmt.int(parts.length / 2) + ' 个' : '成交额最大的 ' + fmt.int(parts.length) + ' 个') + ', 还有 ' + fmt.int(unlisted) + ' 个没列(搜索和筛选也只在列出来的里面找)。') : null,
          partsBox));
      var tradesCard = ui.card(tradesTitle,
        h('div', list.length ? h('div.toolbar', tradeSearch, tradeSideSeg, pre.length ? preOnlyBox : null, tradeStat) : null, tradesBox));
      var listsWrap = h('div');
      function mountLists() {
        listsWrap.innerHTML = '';
        if (focusWallet) {
          listsWrap.appendChild(tradesCard);
          listsWrap.appendChild(partsCard);
        } else {
          listsWrap.appendChild(partsCard);
          listsWrap.appendChild(tradesCard);
        }
      }
      function setFocus(w, scrollToFocus) {
        focusWallet = (w || '').trim().toLowerCase();
        PB.setParams({ a: focusWallet });
        drawFocusBar();
        drawPrice();
        drawParts();
        drawTrades();
        mountLists();
        if (scrollToFocus && focusBarSlot.scrollIntoView) focusBarSlot.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      }
      var tradeTimer = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(tradeTimer); });
      tradeSearch.addEventListener('input', function () { clearTimeout(tradeTimer); tradeTimer = setTimeout(function () {
        if (!el.isConnected) return;
        PB.setParams({ tq: tradeSearch.value.trim() });
        drawTrades();
      }, 200); });
      preOnlyBox.firstChild.addEventListener('change', function () { PB.setParams({ po: preOnlyBox.firstChild.checked ? '1' : '' }); drawTrades(); });
      drawFocusBar();
      drawParts();
      drawTrades();
      mountLists();
      el.appendChild(listsWrap);
    }
  };

  // ---------- 观察列表 ----------
  // 看全部市场合计(默认)还是只看当前市场; 选过的记住
  PB.watchScope = function (params) {
    var m = params && params.m;
    return m === 'all' || m === 'cur' ? m : (PB.store.get('watchScope', 'all') === 'cur' ? 'cur' : 'all');
  };
  var watchDraft = { addr: '', note: '' };   // 上面那一行填了一半的: 后台刷新重画时不丢
  views.watch = {
    title: '观察列表',
    load: function (ctx) {
      var all = PB.watchScope(ctx.params) === 'all';
      return PB.api('/api/watch?' + PB.qs({ market: all ? 'all' : ctx.market, end: ctx.end, days: ctx.days }), { signal: ctx.signal });
    },
    render: function (ctx, d, el) {
      var all = d.market === 'all';
      var seg = ui.seg([['all', '全部市场合计'], ['cur', '只看 ' + ui.marketLabel(ctx.market)]], all ? 'all' : 'cur', function (v) {
        PB.store.set('watchScope', v);
        PB.setParams({ m: v }, true, true);
      });
      var batchBtn = h('button', { type: 'button', onclick: function () { ui.batchWatchModal(PB.refresh); } }, '批量加入');
      var exportBtn = h('button', { type: 'button', disabled: !d.rows.length, onclick: function () {
        var payload = {
          version: 1,
          exported_at: new Date().toISOString(),
          items: d.rows.map(function (r) { return { wallet: r.wallet, note: r.note || '', remark: r.remark || '' }; })
        };
        ui.downloadJson('poly_watchlist_' + (PB.meta.today || 'export') + '.json', payload);
        PB.toast('已导出 ' + d.rows.length + ' 个观察地址');
      } }, '导出 JSON');
      var fileInput = h('input', { type: 'file', accept: '.json,application/json', hidden: true, onchange: function () {
        var f = fileInput.files && fileInput.files[0];
        fileInput.value = '';
        if (!f) return;
        var reader = new FileReader();
        reader.onload = function () {
          var parsed;
          try { parsed = JSON.parse(String(reader.result || '')); } catch (e) { PB.toast('JSON 文件解析失败', true); return; }
          var rawList = Array.isArray(parsed) ? parsed : (parsed && Array.isArray(parsed.items) ? parsed.items : null);
          if (!rawList || !rawList.length) { PB.toast('JSON 里没有找到可导入的地址列表', true); return; }
          var items = [], remList = [], bad = 0;
          rawList.forEach(function (it) {
            var raw = typeof it === 'string' ? it : it && it.wallet;
            var w = ui.extractAddress(typeof raw === 'string' ? raw : '');
            if (!/^0x[0-9a-f]{40}$/.test(w)) { bad++; return; }
            var n = it && typeof it.note === 'string' ? it.note.trim().slice(0, 200) : '';
            items.push(n ? { wallet: w, note: n } : { wallet: w });
            var rm = it && typeof it.remark === 'string' ? it.remark.trim().slice(0, 40) : '';
            if (rm && PB.remarks[w] !== rm) remList.push({ wallet: w, name: rm });
          });
          if (!items.length) { PB.toast('JSON 里没有合法的 0x 地址', true); return; }
          PB.api('/api/watch', { method: 'POST', body: { items: items } })
            .then(function (res) {
              var said = '导入完成: 新增 ' + (res.added || 0) + ' · 更新备注 ' + (res.updated || 0) + (bad ? ' · ' + bad + ' 条不是地址, 跳过了' : '');
              if (!remList.length) return { text: said, bad: false };
              // 备注名是另外存的: 没存上的要说, 不能算在"完成"里
              return PB.api('/api/remark', { method: 'POST', body: { items: remList } }).then(function (x) {
                return { text: said + ' · 备注名存上 ' + x.saved + ' 个' + (x.failed ? ', ' + x.failed + ' 个没存上(备注名存满了)' : ''), bad: x.failed > 0 };
              }, function (err) { return { text: said + ' · 备注名没存上: ' + err.message, bad: true }; });
            })
            .then(function (x) { PB.toast(x.text, x.bad); return PB.reloadLists(); })
            .then(PB.refresh)
            .catch(function (err) { PB.toast((err && err.message) || '导入失败', true); });
        };
        reader.readAsText(f);
      } });
      var importBtn = h('button', { type: 'button', onclick: function () { fileInput.click(); } }, '导入 JSON');
      el.appendChild(h('div.pagehead', h('h2', '观察列表'),
        h('div.pagesub', '观察名单和备注名各市场共用 · 下面是 ' + (all ? '全部 ' + PB.meta.markets.length + ' 个市场合计' : ui.marketLabel(ctx.market)) + ' · ' + spanLabel(ctx) + ' · 金额单位 USDC'),
        h('div.headbtns', seg)));
      if (!all) el.appendChild(ui.progress(d.progress, ui.marketLabel(ctx.market)));
      else {
        // 一个地址也没有: 后台不会为它补全部市场的历史
        var gapsNote = d.rows.length ? ui.gapsText(d.gaps) : null, early = ui.tooOld(ctx.d1);
        el.appendChild(h('div.progress' + (gapsNote && !PB.meta.offline ? '.busy' : ''), h('span', '页面数据 ' + fmt.time(PB.dataAt / 1000, false, true) + ' 取 · ',
          gapsNote ? [gapsNote + ', 合计还会变', PB.meta.offline ? null : ui.whenLive(', 页面会自己更新', ', 后台恢复以后会自己更新', ', 磁盘剩得不多, 以前的日子先不补', true)] : '只算已统计好的轮次; 各市场统计到几点见各自的排行榜',
          early ? ' · ' + early : '',
          PB.meta.offline ? ' · 离线模式' : '')));
      }
      var unfinished = all ? !!(d.gaps && d.gaps.markets) || !!ui.tooOld(ctx.d1) : ui.unfinished(d.progress);
      var addr = h('input.watch-addr', { type: 'text', placeholder: '地址 0x… 或粘贴 Polymarket 主页链接', value: watchDraft.addr, oninput: function () { watchDraft.addr = addr.value; } });
      var note = h('input', { type: 'text', placeholder: '观察备注(可不填)', maxlength: 200, value: watchDraft.note, oninput: function () { watchDraft.note = note.value; } });
      el.appendChild(h('form.toolbar', { onsubmit: function (e) {
        e.preventDefault();
        var w = ui.extractAddress(addr.value);
        if (w !== addr.value.trim()) watchDraft.addr = addr.value = w;
        var bad = ui.addrProblem(w);
        if (bad) { PB.toast(bad, true); return; }
        // 备注没填就不带: 已经在列表里的, 原来的备注不会被清掉
        var n = note.value.trim();
        PB.api('/api/watch', { method: 'POST', body: n ? { wallet: w, note: n } : { wallet: w } })
          .then(function (res) {
            watchDraft = { addr: '', note: '' };
            PB.toast(res.added ? '已加入观察列表' : n ? '已经在观察列表里, 备注改好了' : '已经在观察列表里了');
            return PB.reloadLists();
          }).then(PB.refresh)
          .catch(function (err) { PB.toast(err.message, true); });
      } }, addr, note, h('button.primary', { type: 'submit' }, '加入观察'), batchBtn, h('span.grow'), exportBtn, importBtn, fileInput));
      // 看全部市场时, 链接去它盈亏最大的那个市场(不然打开的可能是它没玩过的市场)
      function where(r) { return all && r.markets && r.markets.length ? { market: r.markets[0][0] } : {}; }
      function open(r) { PB.open(PB.link('address', r.wallet, where(r))); }
      function editNote(r) {
        return function (e) {
          if (e && e.stopPropagation) e.stopPropagation();
          ui.editModal({
            title: '编辑观察备注',
            label: ui.displayName(r.wallet, r.name) || fmt.addr(r.wallet),
            value: r.note || '',
            placeholder: '输入观察备注…',
            maxLen: 200,
            onSave: function (v) {
              return PB.api('/api/watch', { method: 'POST', body: { wallet: r.wallet, note: v.trim() } })
                .then(function () { PB.toast('观察备注已保存'); return PB.reloadLists(); })
                .then(PB.refresh);
            }
          });
        };
      }
      function editRemark(r) {
        return function (e) {
          if (e && e.stopPropagation) e.stopPropagation();
          ui.editModal({
            title: '编辑备注名',
            label: '给 ' + fmt.addr(r.wallet) + ' 起个全局备注名 (留空即删除)',
            value: r.remark || '',
            placeholder: '输入备注名…',
            maxLen: 40,
            onSave: function (v) {
              return PB.api('/api/remark', { method: 'POST', body: { wallet: r.wallet, name: v.trim() } })
                .then(function () { PB.toast('备注名已保存'); return PB.reloadLists(); })
                .then(PB.refresh);
            }
          });
        };
      }
      var cols = [
        { label: '地址', key: 'who', cell: function (r) {
          var noteM = ui.makeKeyClickable(h('span.editable', { title: '点一下修改观察备注' }, r.note || h('span.muted', '添加备注…')), editNote(r));
          return h('div', ui.who(r.wallet, r.name, where(r)), h('div.watch-note-m', noteM));
        } },
        { label: '观察备注', key: 'note', cls: 'hide-s', cell: function (r) {
          return ui.makeKeyClickable(h('span.editable', { title: '点一下修改观察备注' }, r.note || h('span.muted', '添加备注…')), editNote(r));
        } }
      ];
      if (all) {
        cols.push(
          { label: '合计盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return r.pnl == null ? ui.noTrade(unfinished) : ui.money(r.pnl); } },
          { label: '主要市场', key: 'mk', num: true, get: function (r) { return r.markets ? r.markets.length : 0; }, cell: function (r) {
            if (!r.markets) return h('span.muted', '–');
            return h('div.chips', r.markets.slice(0, 2).map(function (m) {
              return h('a.chip', { href: PB.link('address', r.wallet, { market: m[0] }), title: m[3] + ' 轮 · 成交额 ' + fmt.money(m[2], 0) }, ui.marketLabel(m[0]) + ' ', h('b.' + PB.tone(m[1]), fmt.signed(m[1], 0)));
            }), r.markets.length > 2 ? h('span.chip.more', { title: r.markets.slice(2).map(function (m) { return ui.marketLabel(m[0]) + ' ' + fmt.signed(m[1], 0); }).join('\n') }, '+' + (r.markets.length - 2) + ' 个市场') : null);
          } });
      } else {
        cols.push(
          { label: '名次', key: 'rank', num: true, up: true, get: function (r) { return r.rank; }, cell: function (r) { return r.rank ? fmt.int(r.rank) + ' / ' + fmt.int(d.of) : h('span.muted', '–'); } },
          { label: '盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return r.pnl == null ? ui.noTrade(unfinished) : ui.money(r.pnl); } });
      }
      cols.push(
        { label: '成交额', key: 'v', num: true, cls: 'hide-s', get: function (r) { return r.volume; }, cell: function (r) { return r.volume == null ? '–' : fmt.money(r.volume, 0); } },
        { label: '盘前成交', key: 'pre', num: true, cls: 'hide-m', tip: ui.preTip, get: function (r) { return r.pre_volume; }, cell: function (r) { return ui.preCell(r.pre_volume, r.volume); } },
        { label: '轮数', key: 'n', num: true, cls: 'hide-s', get: function (r) { return r.rounds; }, cell: function (r) { return r.rounds == null ? '–' : r.rounds + ' (胜率 ' + fmt.pct(r.wins, r.rounds) + ')'; } },
        { label: '最近成交', key: 'l', num: true, cls: 'hide-m', get: function (r) { return r.last_ts; }, cell: function (r) {
          if (!r.last_ts) return '–';
          return h('span', fmt.time(r.last_ts, true), all && r.last_market ? h('small.muted', ' ' + ui.marketLabel(r.last_market)) : null);
        } },
        { label: '操作', key: 'x', cell: function (r) {
          return h('span.actbtns',
            h('button.small.hide-s', { type: 'button', title: '设置全局备注名(各页统一显示)', onclick: editRemark(r) }, '备注名'),
            h('a.small.button.hide-s', { href: PB.link('versus', r.wallet, where(r)), title: '查看这个地址的对手方' }, '对手方'),
            h('button.small', { type: 'button', onclick: function (e) {
              e.stopPropagation();
              ui.askUnwatch(r.wallet, r.name, r.note, function () { PB.toast('已从观察列表移除: ' + ui.callName(r.wallet, r.name)); return PB.reloadLists().then(PB.refresh); });
            } }, '移除'));
        } });
      el.appendChild(ui.table(cols, d.rows, { id: all ? 'all' : 'cur', sortKey: 'pnl', empty: '还没有观察的地址; 在上面填一个、点"批量加入"，或在排行榜点 ☆ 收藏', rowClick: open }));
    }
  };

  // ---------- 说明 ----------
  views.help = {
    title: '说明',
    load: function (ctx) { return PB.api('/api/status', { signal: ctx.signal }); },
    every: function () { return 30; },   // 同步到哪了、磁盘还剩多少: 半分钟换一次
    render: function (ctx, d, el) {
      var e = d.engine, doing = (e.tasks || []).map(function (t) { return t.text; });
      // 跟着的日期: 连着的写成一段
      var runs = [];
      (e.days || []).slice().sort().forEach(function (x) {
        var last = runs[runs.length - 1];
        if (last && PB.dates.add(last[1], 1) === x) last[1] = x; else runs.push([x, x]);
      });
      var dayText = runs.reverse().map(function (r) { return r[0] === r[1] ? r[0] : r[0] + ' ~ ' + r[1]; }).join('、') + (runs.length ? '(共 ' + e.days.length + ' 天)' : '');
      el.appendChild(h('div.pagehead', h('h2', '说明'), h('div.pagesub', 'poly ' + PB.meta.version + ' · 时区 ' + PB.meta.tz + (PB.meta.offline ? ' · 离线只看缓存' : ''))));
      el.appendChild(ui.card('后台同步', h('div',
        h('p', PB.meta.offline ? '当前以 --offline 离线模式运行，仅展示本地缓存数据，不会请求外部接口。' : doing.length ? '正在: ' + doing.slice(0, 3).join('; ') + (doing.length > 3 ? ' …… 等 ' + doing.length + ' 件事' : '') : '空闲(每隔几秒看一次有没有新收盘的轮次)'),
        h('p.muted', '跟着的日期: ' + dayText, ' · 已用接口请求 ' + e.requests + ' 次',
          e.lists_ok_at ? ' · 轮次接口最近一次通: ' + fmt.time(e.lists_ok_at, true, true) : '', e.trades_ok_at ? ' · 成交接口最近一次通: ' + fmt.time(e.trades_ok_at, true, true) : ''),
        e.disk ? h('p.muted', '缓存占 ' + fmt.bytes(e.disk.db) + ' · 磁盘还剩 ' + fmt.bytes(e.disk.free) + '(共 ' + fmt.bytes(e.disk.total) + ')') : null,
        e.last_error ? h('p.error', '最近一次出错(' + fmt.time(e.last_error_at, true) + '): ' + e.last_error) : null)));
      el.appendChild(ui.card('盈亏怎么算', h('div.prose',
        h('p', '每一轮、每个地址: 盈亏 = 卖出收到的钱 − 买入花的钱 + 结算时手里的份数 × 每份拿回的钱(赢的一边 1 USDC, 输的 0) − 手续费。'),
        h('p', '成交来自 Polymarket Data API(买卖两边都有, 挂单的、吃单的都算); 拆分(split)、合并(merge)不在成交里, 但它们结算时正好值 1 USDC, 不影响盈亏; 赎回就是把份数换成钱, 已经按结算价算进去了。'),
        h('p', '手续费: Polymarket 只收吃单的, 份数 × 费率 × p × (1 − p); 费率按每一轮写的(BTC 5 / 15 分钟和商品、股指、个股、外汇的日涨跌 0.05, 其余 0.01)。成交接口不直接给手续费, 这里是按公式估的。'),
        h('p', '没算返佣: Polymarket 每天另外发两种, 一种给挂单的(按挂单成交量分档), 一种给吃单的(最近 30 天成交量够大的地址返一部分手续费, 从 10% 到 60%)。所以做市商、大户实际赚的会比这里多一点。'),
        h('p', '拉到的成交先核对再算: 每笔撮合的吃单方、挂单方都在, 两边份数相等; 一轮里所有人的盈亏(不算手续费)加起来是 0; 总份数不比 Polymarket 记的少。没对上的先不统计, 过会儿重新拉; 过了 15 分钟还没对上的先算出来、标上"没对上", 之后隔一阵再查。'),
        h('p', '一轮算在它开盘那一刻(' + PB.meta.tz + ')所在的那一天。只统计已经结算的轮次; 收盘后一般半分钟左右能看到(偶尔有结算很慢的, 最多等 3 天)。没结算的单轮页会自己更新。'),
        h('p', '商品、股指、个股、外汇只在交易时段 / 交易日开, 周末、节假日没有轮次。它们的日涨跌开盘、收盘时间以 Polymarket 写的为准: 股指、个股美东 9:30–16:00; 外汇从前一天美东 17:00 起, 周一那轮从上周五算起, 72 小时。'))));
      el.appendChild(ui.card('对手方与按成交价位的盈亏', h('div.prose',
        h('p', '每一笔链上撮合都正好有一个吃单方(taker)和若干个被吃到的挂单方(maker)。对手方页把同一笔撮合里的双方配对：吃单方的对手是挂单方，挂单方的对手是吃单方。'),
        h('p', '不含手续费时，双方之间严格零和：A 从 B 身上赚的钱，正好等于 B 输给 A 的钱。对所有对手的输赢加总，再减去估算手续费，即与地址净盈亏对账一致。'),
        h('p', '按成交价位的盈亏把每笔买入/卖出折成它自己这一边的成交价(0¢–100¢)，点击分布柱子可直接联动筛选下方的明细表，也可以切换查看买入或卖出价位分布。'))));
      el.appendChild(ui.card('成交额 / 盘前成交额', h('div.prose',
        h('p', '成交额 = 份数 × 成交价, 买入、卖出都算。一个地址的成交额是它挂单成交的加上吃单成交的; 一个市场(或一轮)的成交额只按吃单那一边算, 每笔撮合算一次(挂单那一边是它的对手, 再算一遍就重复了)。'),
        h('p', '盘前成交额是其中开盘前成交的部分: 成交时间早于这一轮的开盘时刻。涨跌市场开盘前就能挂单、成交, 这部分就是盘前。口径和成交额一样: 地址是挂单 + 吃单, 市场是吃单那一边, 所以比例可以直接和成交额比。'),
        h('p', '列了成交额的表基本都有一列"盘前成交": 排行榜(还有"谁在赚钱")、全部市场、地址页、轮次复盘、单轮、观察列表; 导出的 CSV 里也有一列。点"盘前成交"表头按它从大到小排, 再点一下从小到大; 手机、平板上这一列收起来了, 在表格上面的"排序"里选"盘前成交 降序 / 升序", 这一列会显示出来。'),
        h('p', '全部市场里的"前 10 名占"、"API 用户占"和每个地址的"占全部": 分子是这些地址的成交额(挂单 + 吃单), 分母是所有地址成交额之和(也是两边都算), 所有地址加起来正好 100%。不拿上面只算吃单那一边的"全部成交额"当分母, 不然一笔撮合两边都在分子里时会算两次, 比例偏高、能超过 100%。'),
        h('p.muted', '轮次复盘那一页的"成交份数"是 Polymarket 给的, 它网站上的成交量也是这个口径: 一份按 1 美元算, 所以比实际成交的金额大(一份的价格在 0 到 1 美元之间)。还没统计好的轮次只有份数, 没有成交额。'))));
      el.appendChild(ui.card('地址的交易类型', h('div',
        h('p', '排行榜的"类型"列、对手方的类型、地址页的"交易类型"卡片, 都是按这个地址在所选日期、这个市场里的成交推断它像哪类交易者, 不是平台给的身份。十类从上往下看, 第一条对上的就是:'),
        ui.table([
          { label: '类型', key: 'k', cell: function (k) { return ui.kindTag(k.kind); } },
          { label: '怎么分', key: 'r', cell: function (k) { return k.rule; } },
          { label: '是什么意思', key: 'm', cls: 'hide-s', cell: function (k) { return h('span.muted', k.meaning); } }
        ], ui.styles(), { id: 'help-kinds', limit: 20 }),
        h('p.muted', '至少 30 轮、每一条都离门槛有段距离的是"很像"; 不到 30 轮或有的数离门槛很近的是"比较像"; 不到 10 轮的标签是虚线, 仅供参考。参与率、有成交的钟点只按它有成交的那几天算。'))));
      el.appendChild(ui.card('钱包类型 / 是不是 API 用户', h('div',
        h('p', '这一项不是推断, 是到 Polygon 链上查的: 成交里的那个地址是普通私钥地址(EOA), 还是某种合约钱包。排行榜上带 ', ui.apiTag(), ' 的就是私钥钱包。'),
        ui.table([
          { label: '钱包类型', key: 'k', cell: function (k) { return ui.walletTag(k); } },
          { label: '说明', key: 'm', cell: function (k) { return h('span.muted', ui.walletKinds[k].tip); } }
        ], ['eoa', 'deposit', 'proxy', 'safe', 'contract'], { id: 'help-wallets', limit: 20 }),
        h('p.muted', '私钥钱包(EOA)直接下单高概率为自写程序 / API 用户(也可能含第三方客户端)。用存款钱包 / 邮箱代理 / Safe 的, 有人在网页上点, 也有人用 API 下单(很多做市商就是), 链上看不出来, 要结合它的交易类型(挂单占比、参与率等)一起判断。钱包类型查一次就存进缓存, 新地址后台会接着查, 成交额大的先查。'))));
      el.appendChild(ui.card('快捷键与表格排序', h('div.prose',
        h('p', '1–7：切换顶部页面（在「地址」和「对手方」间切换会自动带入当前地址）'),
        h('p', '← / →：切换前一天 / 后一天（在「单轮复盘」页改为切换上一轮 / 下一轮）'),
        h('p', '日期框：用键盘打的日期按回车才换，Esc 恢复原来的 · 右上角 ◐：跟随系统 / 浅色 / 深色'),
        h('p', '鼠标移到名字上：旁边出现「Polymarket 主页 ↗」和「复制」(完整地址)；点名字本身还是进地址页。手机上没有这个小条，主页链接在地址页、对手方页顶上'),
        h('p', '链接里带着市场、日期和筛选（排行榜还带着排序），收藏或发给别人，打开是同一个样子。看今天时链接里不写日期，明天再打开就是明天的；想留住今天的，过了零点再复制'),
        h('p', '电脑上按住 Ctrl（苹果电脑 ⌘）点表里的一行，或者用鼠标中键点：在新标签页打开，原来的页面还在 · 手机上看图、看轮次地图：点一下看数，在原处再点一下打开'),
        h('p', '/：聚焦当前页面的搜索框 · Tab / Enter / 空格：键盘操作表头排序与行跳转 · Esc：关闭弹窗'),
        h('p.muted', '表格：点表头排序，再点一下反过来(↓ 降序 / ↑ 升序)；手机、平板上收起来的列可在表格上方的「排序」下拉里选择并临时展开。'))));
    }
  };
})();
