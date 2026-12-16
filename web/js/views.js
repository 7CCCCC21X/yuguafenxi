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
    return r || name || '';
  };
  // 地址(带备注名 / 昵称), 点了去地址页
  ui.who = function (wallet, name, opts) {
    opts = opts || {};
    var remark = PB.remarks[wallet];
    var label = remark || name;
    var star = PB.watched[wallet] ? h('span.star', { title: '在观察列表里' }, ' ★') : null;
    // 私钥地址(EOA)下单的肯定是自己用 API / 程序交易, 标个 API
    var api = PB.wk[wallet] === 'eoa' ? ui.apiTag() : null;
    var a = h('a.who', { href: PB.link('address', wallet), title: wallet },
      label ? h('span.wname' + (remark ? '.remark' : ''), label, star) : null,
      h('span.waddr' + (label ? '.sub' : ''), fmt.addr(wallet), label ? null : star, api));
    return a;
  };
  // 钱包类型: 链上查的, 不是推断。只有私钥钱包能断定是 API 用户
  ui.walletKinds = {
    eoa: { name: '私钥钱包', api: '肯定是 API 用户', tip: '下单的是普通私钥地址(EOA), 链上没有合约。网页 / App 下单用的都是平台建的合约钱包, 只有自己写程序用 API 下单才会直接用私钥地址, 所以肯定是 API(程序)交易。' },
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
    if (!/^0x/i.test(t)) return null;
    if (t.length !== 42) return '地址长度不对: 现在 ' + t.length + ' 位, 应该是 42 位(0x 加 40 个字符), 看看是不是少复制了';
    if (!/^0x[0-9a-fA-F]{40}$/.test(t)) return '地址里有不是 0-9、a-f 的字符';
    return null;
  };
  // 地址页、对手方页顶上的查找框: 提交前先检查, 地址明显不对就不跳
  ui.lookupForm = function (view, value, button) {
    var input = h('input.search', { type: 'search', placeholder: '填地址(0x…)、备注名或昵称', value: value || '' });
    return h('form.toolbar', { onsubmit: function (e) {
      e.preventDefault();
      var v = input.value.trim();
      if (!v) return;
      var bad = ui.addrProblem(v);
      if (bad) { PB.toast(bad, true); input.focus(); return; }
      PB.go(view, v);
    } }, input, h('button.primary', { type: 'submit' }, button));
  };
  // 找不到地址 / 名字: 说清楚是哪里不对、下一步怎么办(查找框留在上面, 改了直接再查)
  ui.lookupError = function (text, msg) {
    var hint = ui.addrProblem(text) || (/^0x/i.test(text || '') ? '' : '按备注名或 Polymarket 昵称找没找到; 昵称要一字不差, 也可以去排行榜里搜一下。');
    return h('div.error', h('div', msg), hint ? h('div', hint) : null);
  };
  ui.error = function (e) { return h('p.error', '出错了: ' + (e && e.message || e)); };
  ui.seg = function (options, value, onpick) {
    return h('div.seg', options.map(function (o) {
      return h('button' + (o[0] === value ? '.on' : ''), { type: 'button', onclick: function () { onpick(o[0]); } }, o[1]);
    }));
  };

  // 轻量编辑弹窗(替代 window.prompt): 支持 Escape 取消、Enter 保存、点击遮罩关闭
  var modalSeq = 0;
  ui.editModal = function (opts) {
    opts = opts || {};
    var prevFocus = document.activeElement;
    var titleId = 'pb-modal-title-' + (++modalSeq);
    var input = h('input.modal-input', {
      type: 'text',
      value: opts.value || '',
      placeholder: opts.placeholder || '',
      maxlength: opts.maxLen || null
    });
    var saveBtn = h('button.primary', { type: 'submit' }, '保存');
    var cancelBtn = h('button', { type: 'button', onclick: close }, '取消');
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
      h('div.modal-actions', cancelBtn, saveBtn));
    var bg = h('div.modal-bg', { onclick: function (e) { if (e.target === bg) close(); } }, form);
    function onKey(e) {
      if (e.key === 'Escape') { e.preventDefault(); close(); }
    }
    function close() {
      document.removeEventListener('keydown', onKey);
      if (bg.parentNode) bg.parentNode.removeChild(bg);
      if (prevFocus && prevFocus.focus) try { prevFocus.focus(); } catch (e) { /* ignore */ }
    }
    document.addEventListener('keydown', onKey);
    document.body.appendChild(bg);
    input.focus();
    input.select();
  };

  // 进度: 这段日期里的轮次统计到哪了
  ui.progress = function (p, label) {
    if (!p) return null;
    var done = p.fetched, total = p.total, resolved = p.resolved;
    var listedAll = (p.days || []).every(function (d) { return d.listed; });
    var multi = (p.days || []).length > 1;
    var at = function (ts) { return fmt.time(ts, multi); };
    var parts = [];
    if (!listedAll && total === 0) parts.push('正在向 Polymarket 列出这段日期的轮次 ……');
    else {
      // 统计到几点: 用户最想确认的是"刚收盘的那一轮算进来没有"
      parts.push(done ? h('span', '已统计到 ', h('b', at(p.last_fetched)), ' 收盘的那一轮(共 ' + done + ' 轮)') : '还没有统计好的轮次');
      if (done < resolved) parts.push('还有 ' + (resolved - done) + ' 轮已结算、正在拉成交(最晚 ' + at(p.last_resolved) + ' 收盘), 页面会自己更新');
      else if (total > resolved) parts.push('还有 ' + (total - resolved) + ' 轮没开始或没结算');
    }
    var pct = resolved ? Math.round(done * 100 / Math.max(1, resolved)) : 0;
    var busy = done < resolved || (!listedAll && total === 0);
    var meta = [PB.dataAt ? '页面数据 ' + fmt.time(PB.dataAt / 1000, false, true) + ' 取' : null, '金额单位 USDC'].filter(Boolean).join(' · ');
    return h('div.progress' + (busy ? '.busy' : ''), {
      title: '一轮收盘后要等 Polymarket 结算(一般 1~2 分钟)才能统计; 后台统计好了页面会自己更新'
    }, h('span', label ? label + ': ' : '', parts.map(function (x, i) { return [i ? ' · ' : '', x]; })),
      busy && resolved ? h('div.pbar', h('i', { style: { width: pct + '%' } })) : null,
      h('span.muted.pmeta', meta));
  };

  // 能排序的表: cols = [{label, key, num, get(row) 排序用, cell(row, i), cls}], opts = {id, limit, rowClick, sortKey, desc, urlSort, onSort}
  // id: 这一页里固定的表名(记排序用, 每个调用的地方都给); urlSort: sortKey 来自地址栏, 以地址栏为准, 不用记住的排序
  // 点表头排序, 再点一下反过来。窄屏(平板、手机)上 hide-m / hide-s 的列收起来了, 点不到表头: 行多的表上面放一个"排序"下拉框,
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
      var head = h('tr', cols.map(function (c, j) {
        var on = state.key === c.key;
        return h('th' + (c.num ? '.num' : '') + (c.get ? '.sortable' : '') + cls[j], {
          onclick: c.get ? function () { setSort(c.key, on ? !state.desc : c.num !== false); } : null, title: c.tip || null
        }, c.label, on ? (state.desc ? ' ↓' : ' ↑') : '');
      }));
      var body = h('tbody', list.slice(0, state.limit).map(function (r, i) {
        var tr = h('tr' + (opts.rowClick ? '.click' : '') + (opts.rowClass ? opts.rowClass(r) : ''), cols.map(function (c, j) {
          return h('td' + (c.num ? '.num' : '') + cls[j], c.cell(r, i));
        }));
        if (opts.rowClick) tr.addEventListener('click', function (e) { if (e.target.closest('a,button,input,.editable')) return; opts.rowClick(r); });
        return tr;
      }));
      wrap.appendChild(h('table.tbl', h('thead', head), body));
      if (list.length > state.limit) {
        wrap.appendChild(h('div.more', h('button', { type: 'button', onclick: function () { state.limit += 300; remember(); draw(); } },
          '再显示 ' + Math.min(300, list.length - state.limit) + ' 行(共 ' + list.length + ' 行)')));
      }
      if (!list.length) wrap.appendChild(ui.empty(opts.empty || '没有数据'));
    }
    draw();
    return wrap;
  };

  function winnerTag(w) {
    if (!w) return h('span.tag.wait', '未结算');
    return h('span.tag.' + (w === 'Up' ? 'up' : w === 'Down' ? 'down' : 'flat'), w);
  }
  ui.winnerTag = winnerTag;

  function spanLabel(ctx) {
    return ctx.d1 === ctx.d2 ? PB.dates.label(ctx.d2) : ctx.d1.slice(5) + ' ~ ' + ctx.d2.slice(5) + '(' + ctx.days + ' 天)';
  }

  // ---------- 排行榜 ----------
  views.board = {
    title: '排行榜',
    keepsParams: true,
    load: function (ctx) { return PB.api('/api/board?' + PB.qs({ market: ctx.market, end: ctx.end, days: ctx.days }), { signal: ctx.signal }); },
    render: function (ctx, data, el) {
      var s = data.summary, rows = data.rows;
      rows.forEach(function (r, i) { r.rank = i + 1; });
      var q = ctx.params.q || '', minRounds = +(ctx.params.min || 0), onlyWatch = ctx.params.w === '1', kindSel = ctx.params.k || '', wkSel = ctx.params.wk || '';
      el.appendChild(h('div.pagehead',
        h('h2', ui.marketLabel(ctx.market) + ' · 盈利排行榜'),
        h('div.pagesub', spanLabel(ctx) + ' · 时区 ' + PB.meta.tz + ' · 手续费按费率估算, 不含挂单返佣')));
      el.appendChild(ui.progress(data.progress));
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
      // 钱包类型(链上查的): 只有私钥钱包能断定是 API 用户
      var nApi = rows.filter(function (r) { return r.wk === 'eoa'; }).length, nChecked = rows.filter(function (r) { return r.wk; }).length;
      var wkBox = h('select', { title: '钱包类型(链上查的): 私钥钱包下单的肯定是 API 用户; 平台钱包(存款 / 邮箱代理 / Safe)看不出' },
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
      var exportLink = h('a.button', { href: '/api/export.csv?' + PB.qs({ market: ctx.market, end: ctx.end, days: ctx.days }) }, '导出 CSV');
      var tableBox = h('div');
      // 排序写进地址栏(s=vol 从大到小, s=vol.up 从小到大): 刷新、返回、分享都还是这个排序
      var sortParam = (ctx.params.s || '').split('.');
      function apply() {
        var text = search.value.trim().toLowerCase(), min = +minSel.value, w = watchBox.firstChild.checked, kind = kindBox.value, wk = wkBox.value;
        PB.setParams({ q: search.value.trim(), min: min || '', w: w ? '1' : '', k: kind, wk: wk });
        drawWho(kind);
        var list = rows.filter(function (r) {
          if (min && r.rounds < min) return false;
          if (kind && r.kind !== kind) return false;
          if (wk === 'api' && r.wk !== 'eoa') return false;
          if (wk === 'platform' && !(r.wk && r.wk !== 'eoa' && r.wk !== 'none')) return false;
          if (w && !PB.watched[r.wallet]) return false;
          if (!text) return true;
          var nm = ((PB.remarks[r.wallet] || '') + ' ' + (r.name || '')).toLowerCase();
          return r.wallet.indexOf(text) >= 0 || nm.indexOf(text) >= 0;
        });
        var activeFilter = !!(text || min || kind || wk || w);
        filterStat.textContent = activeFilter ? '筛出 ' + fmt.int(list.length) + ' / ' + fmt.int(rows.length) + ' 个地址' : '';
        filterStat.hidden = !activeFilter;
        resetBtn.hidden = !activeFilter;
        tableBox.innerHTML = '';
        tableBox.appendChild(ui.table([
          { label: '名次', key: 'rank', num: true, get: function (r) { return r.rank; }, cell: function (r) { return String(r.rank); }, cls: 'rank hide-s' },
          // 手机上名次那一列收起来, 写在地址前面
          { label: '地址', key: 'who', cell: function (r) { return h('span.nw', h('span.show-s.muted', '#' + r.rank + ' '), ui.who(r.wallet, r.name)); } },
          { label: '盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
          { label: '轮数', key: 'rounds', num: true, get: function (r) { return r.rounds; }, cell: function (r) { return String(r.rounds); }, cls: 'hide-s' },
          { label: '类型', key: 'kind', num: false, get: function (r) { return ui.styleOrder(r.kind); }, cell: function (r) { return ui.kindTag(r.kind, r.lv); },
            tip: '按成交行为推断像哪类交易者(做市商、散户……), 不是平台标的身份; 淡的是轮数太少、仅供参考。点地址进去看依据' },
          { label: '成交额', key: 'vol', num: true, get: function (r) { return r.volume; }, cell: function (r) { return fmt.money(r.volume, 0); }, cls: 'hide-s' },
          { label: '盘前成交', key: 'pre', num: true, tip: ui.preTip + '(这个地址: 挂单 + 吃单)', get: function (r) { return r.pre_volume; }, cell: function (r) { return ui.preCell(r.pre_volume, r.volume); }, cls: 'hide-m' },
          { label: '胜率', key: 'win', num: true, get: function (r) { return r.wins / Math.max(1, r.rounds); }, cell: function (r) { return fmt.pct(r.wins, r.rounds); }, cls: 'hide-s' },
          { label: '挂单占比', key: 'maker', num: true, tip: '挂单(maker)成交额占这个地址成交额的比例', get: function (r) { return r.maker / Math.max(1e-9, r.volume); }, cell: function (r) { return fmt.pct(r.maker, r.volume); }, cls: 'hide-s' },
          { label: '手续费', key: 'fee', num: true, get: function (r) { return r.fee; }, cell: function (r) { return fmt.money(r.fee); }, cls: 'hide-m' },
          { label: '最后成交', key: 'last', num: true, get: function (r) { return r.last_ts; }, cell: function (r) { return fmt.time(r.last_ts, ctx.days > 1); }, cls: 'hide-m' }
        ], list, {
          id: 'main', limit: 200, note: wk && nChecked < rows.length ? '钱包类型已查 ' + nChecked + ' / ' + rows.length + ' 个地址(后台在查, 成交额大的先查)' : null, sortKey: sortParam[0] || null, desc: sortParam[1] !== 'up', urlSort: true,
          onSort: function (key, desc) { PB.setParams({ s: key === 'rank' && !desc ? '' : key + (desc ? '' : '.up') }); },
          rowClick: function (r) { PB.go('address', r.wallet); }, empty: rows.length ? '没有符合条件的地址' : '这段日期还没有统计好的轮次'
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
      var whoSum = best ? h('span.whosum', { onclick: toggleWho, title: '展开看每一类' },
        '赚得最多: ', ui.kindTag(best), ' ', ui.money(sums[best]),
        worst !== best ? [' · 亏得最多: ', ui.kindTag(worst), ' ', ui.money(sums[worst])] : null) : null;
      var whoCard = ui.card('谁在赚钱', h('div', whoBox, h('p.muted', '按成交行为推断的交易类型(见地址页的"交易类型"和"说明"), 不是平台标的身份 · 点一行, 下面的榜单只看这一类(再点一次看全部)')),
        h('span', whoSum, ' ', whoBtn));
      if (!whoOpen) whoCard.classList.add('folded');
      if (rows.length) el.appendChild(whoCard);
      var timer = null;
      // 防抖: 200ms 后才筛; 那时页面已经换掉了(el 不在文档里)就什么都别做, 不然会把 q/min/k 写进下一页的地址栏
      search.addEventListener('input', function () { clearTimeout(timer); timer = setTimeout(function () { if (!el.isConnected) return; apply(); }, 200); });
      minSel.addEventListener('change', apply);
      kindBox.addEventListener('change', apply);
      wkBox.addEventListener('change', apply);
      watchBox.firstChild.addEventListener('change', apply);
      el.appendChild(h('div.toolbar', search, minSel, kindBox, wkBox, watchBox, filterStat, resetBtn, h('span.grow'), exportLink));
      el.appendChild(tableBox);
      apply();
    }
  };

  // ---------- 全部市场 ----------
  views.all = {
    title: '全部市场',
    keepsParams: true,
    load: function (ctx) {
      var main = PB.api('/api/overall?' + PB.qs({ end: ctx.end, days: ctx.days }), { signal: ctx.signal });
      var one = ctx.params.a ? PB.api('/api/overall?' + PB.qs({ end: ctx.end, days: ctx.days, address: ctx.params.a }), { signal: ctx.signal }).catch(function (e) { return { error: e.message }; }) : Promise.resolve(null);
      return Promise.all([main, one]).then(function (x) { return { main: x[0], one: x[1] }; });
    },
    render: function (ctx, data, el) {
      var main = data.main;
      // 按盈亏 / 按成交额排名(by=vol), 写在链接里
      var byVol = ctx.params.by === 'vol';
      var totalVol = main.markets.reduce(function (a, m) { return a + m.volume; }, 0);
      var totalPre = main.markets.reduce(function (a, m) { return a + (m.pre_volume || 0); }, 0);
      el.appendChild(h('div.pagehead', h('h2', byVol ? '全部市场 · 成交额排名' : '全部市场 · 合起来的盈亏'), h('div.pagesub', spanLabel(ctx) + ' · 看板管的 ' + main.markets.length + ' 个市场 · 金额单位 USDC')));
      var pending = main.markets.filter(function (m) { return m.fetched < m.resolved; });
      if (pending.length) el.appendChild(h('div.progress.busy', '还有 ' + pending.length + ' 个市场在拉成交(' + pending.slice(0, 4).map(function (m) { return m.label + ' 差 ' + (m.resolved - m.fetched) + ' 轮'; }).join('、') + (pending.length > 4 ? ' ……' : '') + '), 页面会自己更新'));
      // 一个地址
      var input = h('input.search', { type: 'search', placeholder: '填地址 / 备注名 / 昵称, 看它在各个市场的盈亏', value: ctx.params.a || '' });
      var form = h('form.toolbar', { onsubmit: function (e) { e.preventDefault(); PB.setParams({ a: input.value.trim() }, true); } }, input, h('button.primary', { type: 'submit' }, '查看'),
        ctx.params.a ? h('button', { type: 'button', onclick: function () { PB.setParams({ a: '' }, true); } }, '收起') : null);
      el.appendChild(form);
      if (data.one) {
        if (data.one.error) el.appendChild(ui.error(data.one.error));
        else el.appendChild(oneAddress(ctx, data.one, byVol));
      }
      // 地址榜
      var rows = main.rows || [];
      // 地址占多少: 地址的成交额买卖两边都算(挂单 + 吃单), 分母就用所有地址成交额之和, 所有地址加起来正好 100%。
      // 不能除以上面的"全部成交额"(只算吃单那一边): 两边都在分子里的撮合会算两次; Up、Down 互补成交时挂单方按它自己那边的价格算, 还会更多
      var sideTotal = rows.reduce(function (a, r) { return a + r.volume; }, 0);
      if (byVol && rows.length) {
        var top10 = rows.filter(function (r) { return r.vrank <= 10; }).reduce(function (a, r) { return a + r.volume; }, 0);
        var apiVol = rows.filter(function (r) { return r.wk === 'eoa'; }).reduce(function (a, r) { return a + r.volume; }, 0);
        el.appendChild(h('div.stats',
          ui.stat('全部成交额', fmt.compact(totalVol) + ' USDC', '按吃单那一边算, ' + main.markets.filter(function (m) { return m.volume > 0; }).length + ' 个市场'),
          ui.stat('盘前成交额', fmt.compact(totalPre) + ' USDC', '占全部成交额 ' + ui.prePct(totalPre, totalVol) + ' · 开盘前成交的'),
          ui.stat('地址', fmt.int(rows.length)),
          ui.stat('前 10 名占', ui.share(top10, sideTotal), '前 10 名的成交额 / 所有地址成交额之和(买卖两边都算)'),
          ui.stat('API 用户 (私钥钱包) 占', ui.share(apiVol, sideTotal), fmt.int(rows.filter(function (r) { return r.wk === 'eoa'; }).length) + ' 个地址 · 只算查出是私钥钱包的')));
      }
      var filter = ctx.params.f || '';
      var multi = ctx.params.mm === '1';
      var sel = h('select', h('option', { value: '' }, '所有市场'), main.markets.map(function (m) { return h('option', { value: m.market, selected: m.market === filter }, '玩过 ' + m.label); }));
      var multiBox = h('label.check', h('input', { type: 'checkbox', checked: multi }), '只看玩了 2 个市场以上的');
      var search = h('input.search', { type: 'search', placeholder: '搜地址 / 备注名 / 昵称', value: ctx.params.q || '' });
      var wkBox = h('select', { title: '钱包类型(链上查的): 私钥钱包下单的肯定是 API 用户' }, [['', '全部钱包'], ['api', 'API 用户']].map(function (o) {
        return h('option', { value: o[0], selected: o[0] === (ctx.params.wk || '') }, o[1]);
      }));
      var box = h('div');
      // 一行的名次: 按成交额时用成交额名次
      function rk(r) { return byVol ? r.vrank : r.rank; }
      var marketCol = { label: '市场', key: 'mk', num: true, get: function (r) { return r.markets.length; }, cell: function (r) {
        var ms = byVol ? r.markets.slice().sort(function (a, b) { return b[2] - a[2]; }) : r.markets;
        return h('div.chips', ms.slice(0, 3).map(function (m) {
          return byVol ? h('span.chip', ui.marketLabel(m[0]) + ' ', h('b', fmt.compact(m[2])))
            : h('span.chip', ui.marketLabel(m[0]) + ' ', h('b.' + PB.tone(m[1]), fmt.signed(m[1], 0)));
        }), r.markets.length > 3 ? h('span.chip.more', '+' + (r.markets.length - 3)) : null);
      }, cls: byVol ? 'hide-s' : null, tip: byVol ? '成交额最大的几个市场' : '盈亏最大的几个市场' };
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
        box.innerHTML = '';
        var rankCol = { label: '名次', key: 'rank', num: true, get: rk, cell: function (r) { return String(rk(r)); }, cls: 'rank hide-s' };
        var whoCol = { label: '地址', key: 'who', cell: function (r) { return h('span.nw', h('span.show-s.muted', '#' + rk(r) + ' '), ui.who(r.wallet, r.name)); } };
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
          ], list, { id: 'vol', limit: 150, sortKey: 'rank', desc: false, rowClick: function (r) { PB.setParams({ a: r.wallet }, true); window.scrollTo(0, 0); }, empty: rows.length ? '没有符合条件的地址' : '这段日期还没有统计好的轮次' }));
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
        ], list, { id: 'main', limit: 150, rowClick: function (r) { PB.setParams({ a: r.wallet }, true); window.scrollTo(0, 0); }, empty: rows.length ? '没有符合条件的地址' : '这段日期还没有统计好的轮次' }));
      }
      [sel, multiBox.firstChild, wkBox].forEach(function (x) { x.addEventListener('change', apply); });
      var t = null; search.addEventListener('input', function () { clearTimeout(t); t = setTimeout(function () { if (!el.isConnected) return; apply(); }, 200); });
      if (byVol) el.appendChild(marketsCard(ctx, main, rows));
      var bySeg = ui.seg([['pnl', '按盈亏'], ['vol', '按成交额']], byVol ? 'vol' : 'pnl', function (v) { PB.setParams({ by: v === 'vol' ? 'vol' : '' }, true); });
      el.appendChild(ui.card((byVol ? '成交额排名 (' : '地址榜 (') + fmt.int(main.addresses) + ' 个地址)', h('div', h('div.toolbar', search, sel, wkBox, multiBox), box), bySeg));
      apply();
      // 各个市场(按成交额时放在地址榜前面)
      if (!byVol) el.appendChild(marketsCard(ctx, main, rows));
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
      var per = {};
      r.markets.forEach(function (m) { var g = groupOf(m[0]); if (groups[g]) per[g] = (per[g] || 0) + m[2]; });
      Object.keys(per).forEach(function (g) {
        var x = groups[g];
        if (mode) x.addrs++;
        if (!x.best || per[g] > x.best.v) x.best = { w: r.wallet, n: r.name, v: per[g] };
      });
    });
    var list = order.map(function (g) { return groups[g]; });
    list.slice().sort(function (a, b) { return b.volume - a.volume; }).forEach(function (x, i) { x.rank = i + 1; });
    var head = mode === 'asset' ? '品种' : mode === 'tf' ? '周期' : mode === 'kind' ? '大类' : '市场';
    var tbl = ui.table([
      { label: '名次', key: 'rank', num: true, get: function (x) { return x.rank; }, cell: function (x) { return String(x.rank); }, cls: 'rank' },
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
        return x.best ? h('div.duo', ui.who(x.best.w, x.best.n), h('span.num.muted', fmt.compact(x.best.v))) : h('span.muted', '–');
      }, cls: 'hide-s' },
      { label: '估算手续费', key: 'f', num: true, get: function (x) { return x.fees; }, cell: function (x) { return fmt.money(x.fees, 0); }, cls: 'hide-m' },
      { label: '轮次', key: 'r', num: true, get: function (x) { return x.rounds; }, cell: function (x) {
        return x.fetched < x.resolved ? h('span', x.fetched + ' / ' + x.resolved + ' ', h('small.muted', '(还差 ' + (x.resolved - x.fetched) + ')')) : (x.fetched + ' / ' + x.rounds);
      }, tip: '已统计 / 已结算(或全部)', cls: 'hide-s' }
    ], list, { id: 'mk-' + (mode || 'm'), sortKey: 'v', limit: 50, empty: '还没有数据' });
    var seg = ui.seg([['', '按市场'], ['kind', '按大类'], ['asset', '按品种'], ['tf', '按周期']], mode, function (v) { PB.setParams({ mg: v }, true); });
    return ui.card('各个市场的成交额 (共 ' + fmt.compact(total) + ' USDC · 盘前 ' + fmt.compact(totalPre) + ')', h('div', tbl,
      h('p.muted', '成交额按吃单那一边算(每笔成交只算一次), 只算已经结算、统计好的轮次; 盘前成交是其中开盘前成交的部分(小字是占这个市场成交额的比例); 点市场名看这个市场的成交额排名。'),
      idle.length ? h('p.muted', '所选日期没有轮次的: ' + idle.map(function (m) { return m.label; }).join('、')) : null), seg);
  }

  function oneAddress(ctx, one, byVol) {
    var me = one.me;
    if (!me) return ui.card(fmt.addr(one.address), ui.empty('这个地址在所选日期没有统计到成交'));
    var head = h('div.addrhead', ui.who(one.address, me.name), h('span.muted', byVol ? ' 成交额第 ' + fmt.int(me.vrank) + ' / ' + fmt.int(one.addresses) + ' · 盈亏第 ' + fmt.int(me.rank) : ' 总排名 第 ' + fmt.int(me.rank) + ' / ' + fmt.int(one.addresses)));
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
      h('p', h('a.button', { href: PB.link('address', one.address) }, '打开地址页'))));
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
  var lvMemo = null;   // 地址页"按成交价位"最近一次的结果: {key, at, data}
  views.address = {
    title: '地址',
    load: function (ctx) {
      if (!ctx.arg) return Promise.resolve(null);
      // 找不到也照样画页面(留着查找框), 不整页换成一行报错
      return PB.api('/api/address?' + PB.qs({ wallet: ctx.arg, market: ctx.market, end: ctx.end, days: ctx.days }), { signal: ctx.signal }).catch(function (e) { return { error: e.message }; });
    },
    render: function (ctx, d, el) {
      el.appendChild(ui.lookupForm('address', ctx.arg, '查看'));
      if (!d) { el.appendChild(ui.empty('填一个地址看它怎么交易的; 也可以在排行榜上点一行。')); return; }
      if (d.error) { el.appendChild(ui.lookupError(ctx.arg, d.error)); return; }
      if (d.wallet !== ctx.arg) { PB.replaceArg(d.wallet); }
      var t = d.total;
      var label = d.remark || d.name;
      var watchBtn = h('button', { type: 'button', onclick: function () {
        if (watchBtn.disabled) return;
        watchBtn.disabled = true;   // 请求回来之前别让连点再发一次
        PB.api('/api/watch', { method: 'POST', body: { wallet: d.wallet, remove: d.watched } }).then(function () { PB.toast(d.watched ? '已从观察列表移除' : '已加入观察列表'); return PB.reloadLists(); }).then(PB.refresh)
          .catch(function (err) { watchBtn.disabled = false; PB.toast(err.message, true); });
      } }, d.watched ? '★ 取消观察' : '☆ 观察');
      var remarkBtn = h('button', { type: 'button', onclick: function () {
        ui.editModal({
          title: '编辑备注名',
          label: '给 ' + fmt.addr(d.wallet) + ' 起个备注名 (留空即删除)',
          value: d.remark || '',
          placeholder: '输入备注名…',
          maxLen: 64,
          onSave: function (v) {
            return PB.api('/api/remark', { method: 'POST', body: { wallet: d.wallet, name: v.trim() } })
              .then(function () { PB.toast('备注名已保存'); return PB.reloadLists(); })
              .then(PB.refresh);
          }
        });
      } }, '备注…');
      el.appendChild(h('div.pagehead',
        h('h2', label || fmt.addr(d.wallet), d.remark && d.name ? h('small.muted', ' (' + d.name + ')') : null),
        h('div.pagesub.meta-row',
          h('code.copy', { title: '点一下复制', onclick: function () { PB.copy(d.wallet).then(function () { PB.toast('地址已复制'); }); } }, d.wallet),
          h('a.nw', { href: 'https://polymarket.com/profile/' + d.wallet, target: '_blank', rel: 'noopener' }, 'Polymarket 主页 ↗'),
          d.rpc ? ui.walletTag(d.wallet_kind) : null),
        h('div.headbtns', watchBtn, remarkBtn, h('a.button', { href: PB.link('versus', d.wallet) }, '对手方'))));
      el.appendChild(ui.progress(d.progress, ui.marketLabel(ctx.market)));
      el.appendChild(h('div.stats',
        ui.stat(ui.marketLabel(ctx.market) + ' 盈亏', ui.money(t.pnl), d.rank ? '第 ' + fmt.int(d.rank) + ' / ' + fmt.int(d.of) + ' 名' : (t.rounds ? '' : '这个市场没有成交'), 'big'),
        ui.stat('成交额', fmt.money(t.volume, 0), ['挂单 ' + fmt.pct(t.maker, t.volume) + ' · 吃单 ' + fmt.pct(t.taker, t.volume), h('br'),
          h('span', { title: ui.preTip }, '盘前 ' + fmt.money(t.pre_volume, 0) + ' (' + ui.prePct(t.pre_volume, t.volume) + ')')]),
        ui.stat('轮数', fmt.int(t.rounds), '赚 ' + fmt.int(t.wins) + ' 轮 · 胜率 ' + fmt.pct(t.wins, t.rounds)),
        ui.stat('估算手续费', fmt.money(t.fee), t.volume ? '占成交额 ' + (t.fee * 100 / t.volume).toFixed(2) + '%' : '只收吃单的'),
        ui.stat('交易类型', d.style ? h('span.clickable', { onclick: function () { var c = document.getElementById('stylecard'); if (c) c.scrollIntoView({ behavior: 'smooth' }); } }, ui.kindTag(d.style.kind, d.style.level), h('small.muted', ' ' + d.style.level_text)) : '–',
          t.rounds ? '两边都买 ' + t.both + ' 轮 · 只买 Up ' + t.up_only + ' · 只买 Down ' + t.down_only : null, 'wide')));
      if (d.style) el.appendChild(styleCard(d.style));
      // 各市场
      if (d.markets.length) {
        var total = d.markets.reduce(function (a, m) { return a + m.pnl; }, 0);
        el.appendChild(ui.card('各市场盈亏', ui.table([
          { label: '市场', key: 'm', cell: function (m) {
            return m.market === ctx.market ? h('span', m.label + ' ', h('span.tag.cur', '正在看')) : h('a', { href: PB.link('address', d.wallet, { market: m.market }) }, m.label);
          } },
          { label: '盈亏', key: 'p', num: true, get: function (m) { return m.pnl; }, cell: function (m) { return ui.money(m.pnl); } },
          { label: '成交额', key: 'v', num: true, get: function (m) { return m.volume; }, cell: function (m) { return fmt.money(m.volume, 0); } },
          { label: '盘前成交', key: 'pre', num: true, get: function (m) { return m.pre_volume; }, cell: function (m) { return ui.preCell(m.pre_volume, m.volume); }, cls: 'hide-s', tip: ui.preTip },
          { label: '轮数', key: 'n', num: true, get: function (m) { return m.rounds; }, cell: function (m) { return String(m.rounds); } },
          { label: '胜率', key: 'w', num: true, get: function (m) { return m.wins / Math.max(1, m.rounds); }, cell: function (m) { return fmt.pct(m.wins, m.rounds); }, cls: 'hide-s' }
        ], d.markets, { id: 'markets' }), h('span.muted', d.markets.length + ' 个市场合计 ', ui.money(total))));
      }
      if (!t.rounds) return;
      // 累计盈亏(按轮)
      var rounds = d.rounds.slice().reverse();
      var cum = 0, pts = rounds.map(function (r) {
        cum += r.pnl;
        return { x: r.start_ts, y: cum, tip: [fmt.time(r.start_ts, true) + ' 那一轮', '这一轮 ' + fmt.signed(r.pnl), '累计 ' + fmt.signed(cum)] };
      });
      pts.unshift({ x: rounds[0].start_ts - 1, y: 0, tip: ['开始', '0'] });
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
      var mode = ctx.params.dm || 'pnl';
      var dailyBox = h('div');
      function drawDaily() {
        dailyBox.innerHTML = '';
        if (mode === 'table') {
          dailyBox.appendChild(ui.table([
            { label: '日期', key: 'd', get: function (x) { return x.day; }, cell: function (x) { return PB.dates.label(x.day); } },
            { label: '盈亏', key: 'p', num: true, get: function (x) { return x.pnl; }, cell: function (x) { return x.rounds ? ui.money(x.pnl) : h('span.muted', '没成交'); } },
            { label: '成交额', key: 'v', num: true, get: function (x) { return x.volume; }, cell: function (x) { return fmt.money(x.volume, 0); } },
            { label: '盘前成交', key: 'pre', num: true, get: function (x) { return x.pre_volume; }, cell: function (x) { return ui.preCell(x.pre_volume, x.volume); }, cls: 'hide-s', tip: ui.preTip },
            { label: '轮数', key: 'n', num: true, get: function (x) { return x.rounds; }, cell: function (x) { return String(x.rounds); } },
            { label: '胜率', key: 'w', num: true, get: function (x) { return x.wins / Math.max(1, x.rounds); }, cell: function (x) { return fmt.pct(x.wins, x.rounds); } }
          ], daily.slice().reverse(), { id: 'daily' }));
        } else {
          dailyBox.appendChild(charts.bars(daily.map(function (x) {
            return {
              label: x.day, short: x.day.slice(5), value: mode === 'vol' ? x.volume : x.pnl,
              tip: [PB.dates.label(x.day), '盈亏 ' + fmt.signed(x.pnl), '成交额 ' + fmt.money(x.volume, 0) + ' · 盘前 ' + fmt.money(x.pre_volume, 0), x.rounds + ' 轮 · 胜率 ' + fmt.pct(x.wins, x.rounds)],
              onclick: function () { PB.setSpan(x.day, 1); }
            };
          }), { kind: mode === 'vol' ? 'vol' : 'pnl', height: 200 }));
          var active = daily.filter(function (x) { return x.rounds; });
          var vol = daily.reduce(function (a, x) { return a + x.volume; }, 0);
          var preVol = daily.reduce(function (a, x) { return a + (x.pre_volume || 0); }, 0);
          var top = daily.reduce(function (a, x) { return x.volume > (a ? a.volume : -1) ? x : a; }, null);
          dailyBox.appendChild(h('p.muted', ctx.days + ' 天合计成交额 ' + fmt.money(vol, 0) + '(盘前 ' + fmt.money(preVol, 0) + ') · 有成交 ' + active.length + ' 天 · 平均每天 ' + fmt.money(vol / Math.max(1, active.length), 0) + (top ? ' · 最多的是 ' + PB.dates.label(top.day) + '(' + fmt.money(top.volume, 0) + ')' : '')));
        }
      }
      var cols = h('div.cols');
      cols.appendChild(ui.card('累计盈亏 (按轮)', charts.line(pts, { height: 200, area: true, xticks: cumTicks })));
      if (ctx.days > 1) {
        cols.appendChild(ui.card('每天', dailyBox, ui.seg([['pnl', '盈亏'], ['vol', '成交额'], ['table', '每天一行']], mode, function (v) { PB.setParams({ dm: v === 'pnl' ? '' : v }, true); })));
        drawDaily();
      }
      el.appendChild(cols);
      // 每小时
      var hours = d.hours;
      el.appendChild(ui.card('按开盘时刻 (' + PB.meta.tz + ') 的盈亏', charts.bars(hours.map(function (x) {
        return { label: x.hour + ' 点', short: String(x.hour), value: x.pnl, dim: !x.rounds, tip: [PB.pad(x.hour) + ':00 – ' + PB.pad(x.hour) + ':59 开盘的轮次', '盈亏 ' + fmt.signed(x.pnl), x.rounds + ' 轮 · 胜率 ' + fmt.pct(x.wins, x.rounds), '成交额 ' + fmt.money(x.volume, 0) + ' · 盘前 ' + fmt.money(x.pre_volume, 0)] };
      }), { height: 170, maxLabels: 24 })));
      // 按成交价位的盈亏(从存下来的逐笔成交算, 单独请求, 不拖慢上面)
      var lvBox = h('div', h('p.loading', '加载中 ……'));
      el.appendChild(ui.card('按成交价位的盈亏', lvBox, h('a.small', { href: PB.link('versus', d.wallet, { params: { v: 'lv' } }) }, '对手方页里看 →')));
      // 后台刷新时同一个地址、同一段日期且 progress.stamp 没变才复用缓存, 避免比主统计慢一轮
      var lvKey = JSON.stringify([d.wallet, ctx.market, ctx.end, ctx.days, d.progress ? d.progress.stamp : '']);
      if (lvMemo && lvMemo.key === lvKey && Date.now() - lvMemo.at < 60000) {
        lvBox.innerHTML = '';
        lvBox.appendChild(ui.levels(lvMemo.data));
      } else {
        PB.api('/api/versus?' + PB.qs({ wallet: d.wallet, market: ctx.market, end: ctx.end, days: ctx.days, lite: 1 }), { signal: ctx.signal }).then(function (lv) {
          lvMemo = { key: lvKey, at: Date.now(), data: lv };
          if (!el.isConnected) return;   // 已经换页了
          lvBox.innerHTML = '';
          lvBox.appendChild(ui.levels(lv));
        }).catch(function (e) {
          if (PB.aborted(e) || !el.isConnected) return;
          lvBox.innerHTML = ''; lvBox.appendChild(ui.error(e));
        });
      }
      // 每一轮(支持快速筛选)
      var rf = ctx.params.rf || '';
      var roundsBox = h('div');
      var roundCols = [
        { label: '开盘', key: 't', num: true, get: function (r) { return r.start_ts; }, cell: function (r) { return h('a', { href: PB.link('round', r.slug) }, fmt.time(r.start_ts, ctx.days > 1)); } },
        { label: '结果', key: 'w', cell: function (r) { return winnerTag(r.winner); } },
        { label: 'Up 买 / 卖', key: 'u', cls: 'hide-s', cell: function (r) { return sideCell(r.up_buy, r.up_sell); } },
        { label: 'Down 买 / 卖', key: 'dn', cls: 'hide-s', cell: function (r) { return sideCell(r.down_buy, r.down_sell); } },
        { label: '结算时持有', key: 'net', cls: 'hide-m', cell: function (r) { return netCell(r.up_net, r.down_net); } },
        { label: '挂单占比', key: 'mk', num: true, cls: 'hide-m', get: function (r) { return r.maker / Math.max(1e-9, r.maker + r.taker); }, cell: function (r) { return fmt.pct(r.maker, r.maker + r.taker); } },
        { label: '手续费', key: 'f', num: true, cls: 'hide-m', get: function (r) { return r.fee; }, cell: function (r) { return fmt.money(r.fee); } },
        { label: '盈亏', key: 'p', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
        { label: '', key: 'vs', cell: function (r) { return h('a.small.button', { href: PB.link('versus', d.wallet, { params: { r: r.slug } }), title: '它这一轮和谁成交、在哪些价位' }, '对手方'); } }
      ];
      function drawRounds() {
        roundsBox.innerHTML = '';
        var list = d.rounds.filter(function (r) {
          if (rf === 'win') return r.pnl > 0.005;
          if (rf === 'loss') return r.pnl < -0.005;
          if (rf === 'up') return r.winner === 'Up';
          if (rf === 'down') return r.winner === 'Down';
          return true;
        });
        roundsBox.appendChild(ui.table(roundCols, list, { id: 'rounds', limit: 100, rowClick: function (r) { PB.go('round', r.slug); }, empty: '没有符合条件的轮次' }));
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
      drawRounds();
      el.appendChild(ui.card('每一轮 (' + fmt.int(d.rounds.length) + ' 轮)', roundsBox, rfSeg));
    }
  };

  function sideCell(buy, sell) {
    var parts = [];
    if (buy[0] > 0) parts.push(h('div', '买 ' + fmt.shares(buy[0]) + ' 份 @' + fmt.price(buy[1] / buy[0])));
    if (sell[0] > 0) parts.push(h('div.muted', '卖 ' + fmt.shares(sell[0]) + ' 份 @' + fmt.price(sell[1] / sell[0])));
    return parts.length ? parts : h('span.muted', '–');
  }
  function netCell(up, down) {
    var out = [];
    if (Math.abs(up) >= 0.01) out.push(h('span.tag.up', 'Up ' + fmt.shares(up)));
    if (Math.abs(down) >= 0.01) out.push(h('span.tag.down', 'Down ' + fmt.shares(down)));
    return out.length ? out : h('span.muted', '平掉了');
  }

  // ---------- 某一天的轮次 ----------
  views.rounds = {
    title: '轮次复盘',
    load: function (ctx) { return PB.api('/api/rounds?' + PB.qs({ market: ctx.market, day: ctx.end }), { signal: ctx.signal }); },
    render: function (ctx, d, el) {
      var day = d.day;
      var now = Date.now() / 1000;
      var started = d.rounds.filter(function (r) { return r.start_ts <= now || r.winner; });
      var future = d.rounds.filter(function (r) { return r.start_ts > now && !r.winner; });
      var showFut = ctx.params.fut === '1';
      var tableBox = h('div');
      var roundCols = [
        { label: '开盘', key: 't', num: true, get: function (r) { return r.start_ts; }, cell: function (r) { return h('a', { href: PB.link('round', r.slug) }, fmt.span(r.start_ts, r.end_ts)); } },
        { label: '结果', key: 'w', cell: function (r) {
          if (r.winner) return winnerTag(r.winner);
          if (r.start_ts > now) return h('span.tag.flat', '没开盘');
          if (r.end_ts > now) return h('span.tag.live', '进行中');
          return winnerTag(null);
        } },
        { label: '成交额', key: 'v', num: true, get: function (r) { return r.volume; }, cell: function (r) { return fmt.money(r.volume, 0); } },
        // 左边的成交额是 Gamma 给的数, 口径不一定和我们统计的一样: 这里只写金额, 比例(按我们统计的成交算)放在鼠标提示里
        { label: '盘前成交', key: 'pre', num: true, get: function (r) { return r.pre_volume; }, cell: function (r) {
          if (r.pre_volume == null) return h('span.muted', '–');
          if (!(r.pre_volume > 0)) return h('span.muted', '0');
          return h('span', { title: '占这一轮成交的 ' + ui.prePct(r.pre_volume, r.taker_volume) + '(按吃单那一边算, 这一轮共 ' + fmt.money(r.taker_volume, 0) + ' USDC)' }, fmt.money(r.pre_volume, 0));
        }, cls: 'hide-s',
          tip: '开盘前成交的金额(按吃单那一边算, 每笔撮合只算一次), 鼠标停上去看占这一轮成交的比例; 从统计好的逐笔成交算, 还没统计的轮次是 –。左边的成交额是 Polymarket 自己给的数' },
        { label: '地址', key: 'n', num: true, get: function (r) { return r.traders; }, cell: function (r) { return r.fetched ? String(r.traders) : h('span.muted', '–'); }, cls: 'hide-s' },
        { label: '赚得最多', key: 'b', get: function (r) { return r.best ? r.best.pnl : null; }, cell: function (r) { return r.best ? h('div.duo', ui.who(r.best.who[0], r.best.who[1]), ui.money(r.best.pnl)) : h('span.muted', '–'); }, cls: 'hide-s' },
        { label: '亏得最多', key: 'l', num: false, get: function (r) { return r.worst ? r.worst.pnl : null; }, cell: function (r) { return r.worst ? h('div.duo', ui.who(r.worst.who[0], r.worst.who[1]), ui.money(r.worst.pnl)) : h('span.muted', '–'); }, cls: 'hide-m' }
      ];
      function drawTable() {
        tableBox.innerHTML = '';
        var list = (showFut ? d.rounds : started).slice().reverse();
        var emptyMsg = !showFut && future.length
          ? '今天还没有已开盘的轮次(还有 ' + future.length + ' 轮未开盘, 点右上角可查看)'
          : '这一天还没有轮次(或者还在列)';
        tableBox.appendChild(ui.table(roundCols, list, { id: 'rounds', limit: 300, rowClick: function (r) { PB.go('round', r.slug); }, empty: emptyMsg }));
      }
      var futBtn = future.length ? h('button', { type: 'button', onclick: function () {
        showFut = !showFut;
        PB.setParams({ fut: showFut ? '1' : '' });
        futBtn.textContent = showFut ? '隐藏未开盘' : '显示未开盘 (' + future.length + ')';
        drawTable();
      } }, showFut ? '隐藏未开盘' : '显示未开盘 (' + future.length + ')') : null;
      el.appendChild(h('div.pagehead', h('h2', ui.marketLabel(ctx.market) + ' · ' + PB.dates.label(day) + ' 的轮次'),
        h('div.pagesub', 'Up 赢 ' + d.up + ' 轮 · Down 赢 ' + d.down + ' 轮 · 共 ' + d.rounds.length + ' 轮(看几天时只看最后一天)'),
        futBtn ? h('div.headbtns', futBtn) : null));
      el.appendChild(ui.progress(d.progress));
      // 一格一轮的小方块: 一眼看出这天的走势
      if (d.rounds.length) {
        el.appendChild(h('div.strip-legend',
          h('span.legend-item', h('i.swatch.up'), 'Up 赢'),
          h('span.legend-item', h('i.swatch.down'), 'Down 赢'),
          h('span.legend-item', h('i.swatch.wait'), '等结算'),
          h('span.legend-item', h('i.swatch.future'), '未开盘')));
        el.appendChild(h('div.strip', d.rounds.map(function (r) {
          var cls = r.winner === 'Up' ? 'up' : r.winner === 'Down' ? 'down' : (r.end_ts <= now ? 'wait' : 'future');
          return h('a.cell.' + cls, { href: PB.link('round', r.slug), title: fmt.time(r.start_ts) + ' ' + (r.winner || (r.start_ts > now ? '还没开盘' : r.end_ts > now ? '正在进行' : '等结算')) });
        })));
      }
      drawTable();
      el.appendChild(tableBox);
    }
  };

  // ---------- 单轮 ----------
  function relTime(ts, start) {
    var dt = ts - start;
    if (dt < 0) return '开盘前 ' + fmt.dur(-dt);
    return '+' + fmt.dur(dt);
  }
  function navBtn(slug, text, none) {
    return slug ? h('button', { type: 'button', onclick: function () { PB.go('round', slug); } }, text)
      : h('button', { type: 'button', disabled: true, title: none }, text);
  }
  views.round = {
    title: '单轮复盘',
    load: function (ctx) {
      if (!ctx.arg) return Promise.resolve(null);
      return PB.api('/api/round?' + PB.qs({ slug: ctx.arg }), { signal: ctx.signal });
    },
    render: function (ctx, d, el) {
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
      var trades = d.trades;   // [ts, wallet, buy, outcome, size, price, counterparties]
      var now = Date.now() / 1000;
      var status = r.winner ? winnerTag(r.winner) : (r.end_ts > now ? (r.start_ts > now ? h('span.tag.flat', '还没开盘') : h('span.tag.live', '进行中')) : winnerTag(null));
      el.appendChild(h('div.pagehead',
        h('h2', ui.marketLabel(mk) + ' · ' + fmt.span(r.start_ts, r.end_ts, true), ' ', status),
        h('div.pagesub', r.title, ' · ', h('a', { href: 'https://polymarket.com/event/' + r.slug, target: '_blank', rel: 'noopener' }, '在 Polymarket 上看 ↗')),
        h('div.headbtns',
          // 挨着的轮次由服务器给(股票、股指只在交易时段开, 日涨跌跳过周末、节假日, 不能简单地加减一轮); 缓存里没有就不能点
          navBtn(d.prev, '← 上一轮', '缓存里没有上一轮'),
          navBtn(d.next, '下一轮 →', '缓存里没有下一轮'),
          h('span.btn-sep'),
          h('a.button', { href: PB.link('rounds', '', { end: PB.dayOf(r.start_ts) }) }, '这一天的轮次'))));
      var vol = trades.reduce(function (a, t) { return a + t[4] * t[5]; }, 0);
      var pre = trades.filter(function (t) { return t[0] < r.start_ts; });
      var preVol = pre.reduce(function (a, t) { return a + t[4] * t[5]; }, 0);
      el.appendChild(h('div.stats',
        ui.stat('成交额', fmt.money(vol, 0), fmt.int(trades.length) + ' 笔吃单'),
        ui.stat('参与地址', fmt.int(d.participants.length)),
        ui.stat('盘前成交额', fmt.money(preVol, 0), fmt.int(pre.length) + ' 笔 · 占成交额 ' + ui.prePct(preVol, vol)),
        ui.stat('费率', r.fee_rate ? String(r.fee_rate) : '免手续费', '吃单手续费 = 份数 × 费率 × p × (1 − p)')));
      // Up 的成交价走势: 有较早盘前成交时默认只看盘中窗口, 可切回含盘前全部
      if (trades.length) {
        var dur = Math.max(60, r.end_ts - r.start_ts);
        var pad = Math.max(120, Math.round(dur * 0.35));
        var cutoff = r.start_ts - pad;
        var earlyPre = trades.filter(function (t) { return t[0] < cutoff; });
        var liveTrades = trades.filter(function (t) { return t[0] >= cutoff && t[0] <= r.end_ts; });
        var hasEarly = earlyPre.length > 0 && liveTrades.length > 0;
        var chartMode = hasEarly ? 'live' : 'all';
        var priceBox = h('div');
        var preNote = hasEarly ? h('span.muted.small') : null;
        function drawPrice() {
          priceBox.innerHTML = '';
          var shown = chartMode === 'live' ? liveTrades : trades;
          if (preNote) preNote.textContent = chartMode === 'live' ? '盘前 ' + pre.length + ' 笔 (已隐藏 ' + earlyPre.length + ' 笔早期)' : '盘前共 ' + pre.length + ' 笔';
          var pts = shown.map(function (t) { return { x: t[0], y: t[3] === 0 ? t[5] : 1 - t[5] }; });
          var dots = shown.map(function (t) {
            var up = t[3] === 0 ? t[5] : 1 - t[5];
            return { x: t[0], y: up, r: Math.min(6, 1.5 + Math.sqrt(t[4] * t[5]) / 6), cls: t[3] === 0 ? 'up' : 'down',
              tip: [fmt.time(t[0], false, true) + ' (' + relTime(t[0], r.start_ts) + ')', ui.displayName(t[1], names[t[1]]) || fmt.addr(t[1]), (t[2] ? '买 ' : '卖 ') + (t[3] === 0 ? 'Up ' : 'Down ') + fmt.shares(t[4]) + ' 份 @' + fmt.price(t[5]), '折合 Up ' + fmt.price(up)] };
          });
          var x0 = chartMode === 'live' ? Math.min(r.start_ts, shown[0][0]) : Math.min(r.start_ts, trades[0][0]);
          var x1 = chartMode === 'live' ? Math.max(r.end_ts, shown[shown.length - 1][0]) : Math.max(r.end_ts, trades[trades.length - 1][0]);
          var xt = [
            { x: r.start_ts, label: '开盘 ' + fmt.time(r.start_ts), mark: true },
            { x: r.end_ts, label: '收盘 ' + fmt.time(r.end_ts), mark: true }
          ];
          priceBox.appendChild(charts.line(pts, { height: 240, min: 0, max: 1, x0: x0, x1: x1, ticks: [0, 0.25, 0.5, 0.75, 1], yfmt: function (v) { return Math.round(v * 100) + '¢'; }, xticks: xt, dots: dots, cls: 'price', step: true }));
        }
        drawPrice();
        var priceExtra = null;
        if (hasEarly) {
          var mkPriceSeg = function () {
            return ui.seg([['live', '盘中走势'], ['all', '含盘前全部']], chartMode, function (v) {
              chartMode = v;
              var n = mkPriceSeg(); pSeg.replaceWith(n); pSeg = n;
              drawPrice();
            });
          };
          var pSeg = mkPriceSeg();
          priceExtra = h('span.chartctrl', preNote, pSeg);
        }
        el.appendChild(ui.card('成交价走势 (按 Up 折算; 蓝点是 Up 的成交, 橙点是 Down 的)', priceBox, priceExtra));
      }
      // 参与的地址(支持搜索 + 结算后按盈亏筛选)
      var parts = d.participants;
      var partSearch = h('input.search', { type: 'search', placeholder: '搜地址 / 备注名 / 昵称' });
      var pf = '';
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
        { label: '', key: 'vs', cls: 'hide-s', cell: function (p) { return r.fetched ? h('a.small.button', { href: PB.link('versus', p.wallet, { params: { r: r.slug } }) }, '对手方') : null; } }
      ];
      function drawParts() {
        var q = partSearch.value.trim().toLowerCase();
        var filtered = parts.filter(function (p) {
          if (pf === 'win' && !(p.pnl != null && p.pnl > 0.005)) return false;
          if (pf === 'loss' && !(p.pnl != null && p.pnl < -0.005)) return false;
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
      partSearch.addEventListener('input', function () { clearTimeout(partTimer); partTimer = setTimeout(function () { if (el.isConnected) drawParts(); }, 180); });
      var pfSeg = null;
      if (r.winner) {
        var mkPfSeg = function () {
          return ui.seg([['', '全部'], ['win', '盈利'], ['loss', '亏损']], pf, function (v) {
            pf = v;
            var n = mkPfSeg(); pfSeg.replaceWith(n); pfSeg = n;
            drawParts();
          });
        };
        pfSeg = mkPfSeg();
      }
      drawParts();
      el.appendChild(ui.card('参与的地址 (' + fmt.int(parts.length) + ')' + (r.fetched ? '' : ' · 还没进缓存, 按现拉的成交算'),
        h('div', parts.length ? h('div.toolbar', partSearch, pfSeg, partStat) : null, partsBox)));
      // 逐笔(支持按吃单 / 对手地址与名字搜索)
      var list = trades.slice().reverse();
      var tradeSearch = h('input.search', { type: 'search', placeholder: '搜吃单或对手地址 / 备注名 / 昵称' });
      var tradeStat = h('span.filter-stat.muted');
      var tradesBox = h('div');
      var tradeCols = [
        { label: '时间', key: 't', num: true, get: function (t) { return t[0]; }, cell: function (t) { return h('span', { title: fmt.time(t[0], true, true) }, relTime(t[0], r.start_ts)); } },
        { label: '吃单', key: 'w', cell: function (t) { return ui.who(t[1], names[t[1]]); } },
        { label: '方向', key: 's', cell: function (t) { return h('span', (t[2] ? '买 ' : '卖 '), h('span.tag.' + (t[3] === 0 ? 'up' : 'down'), t[3] === 0 ? 'Up' : 'Down')); } },
        { label: '份数', key: 'n', num: true, get: function (t) { return t[4]; }, cell: function (t) { return fmt.shares(t[4]); } },
        { label: '价格', key: 'p', num: true, get: function (t) { return t[5]; }, cell: function (t) { return fmt.price(t[5]); } },
        { label: '金额', key: 'v', num: true, cls: 'hide-s', get: function (t) { return t[4] * t[5]; }, cell: function (t) { return fmt.money(t[4] * t[5]); } },
        { label: '对手(挂单)', key: 'c', cls: 'hide-s', cell: function (t) {
          var cps = t[6] || [];
          if (!cps.length) return h('span.muted', '–');
          return h('div.cps', cps.slice(0, 3).map(function (c) {
            return h('div', ui.who(c[0], names[c[0]]), h('small.muted', ' ' + (c[1] ? '买' : '卖') + (c[2] === 0 ? ' Up ' : ' Down ') + fmt.shares(c[3]) + ' @' + fmt.price(c[4])));
          }), cps.length > 3 ? h('small.muted', '还有 ' + (cps.length - 3) + ' 个') : null);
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
        var filtered = q ? list.filter(function (t) {
          if (matchAddr(t[1], q)) return true;
          var cps = t[6] || [];
          for (var i = 0; i < cps.length; i++) if (matchAddr(cps[i][0], q)) return true;
          return false;
        }) : list;
        tradeStat.textContent = q ? '筛出 ' + fmt.int(filtered.length) + ' / ' + fmt.int(list.length) + ' 笔' : '';
        tradeStat.hidden = !q;
        tradesBox.innerHTML = '';
        tradesBox.appendChild(ui.table(tradeCols, filtered, { id: 'trades', limit: 200, empty: q ? '没有符合条件的成交' : '这一轮还没有成交' }));
      }
      var tradeTimer = null;
      tradeSearch.addEventListener('input', function () { clearTimeout(tradeTimer); tradeTimer = setTimeout(function () { if (el.isConnected) drawTrades(); }, 180); });
      drawTrades();
      el.appendChild(ui.card('逐笔成交 (吃单一方; 对手是挂单的)',
        h('div', list.length ? h('div.toolbar', tradeSearch, tradeStat) : null, tradesBox)));
    }
  };

  // ---------- 观察列表 ----------
  // 看全部市场合计(默认)还是只看当前市场; 选过的记住
  PB.watchScope = function (params) {
    var m = params && params.m;
    return m === 'all' || m === 'cur' ? m : (PB.store.get('watchScope', 'all') === 'cur' ? 'cur' : 'all');
  };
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
        PB.setParams({ m: v }, true);
      });
      el.appendChild(h('div.pagehead', h('h2', '观察列表'),
        h('div.pagesub', '观察名单和备注名各市场共用 · 下面是 ' + (all ? '全部 ' + PB.meta.markets.length + ' 个市场合计' : ui.marketLabel(ctx.market)) + ' · ' + spanLabel(ctx) + ' · 金额单位 USDC'),
        h('div.headbtns', seg)));
      if (!all) el.appendChild(ui.progress(d.progress, ui.marketLabel(ctx.market)));
      else el.appendChild(h('div.progress', h('span', '页面数据 ' + fmt.time(PB.dataAt / 1000, false, true) + ' 取 · 只算已统计好的轮次; 各市场统计到几点见各自的排行榜')));
      var addr = h('input', { type: 'text', placeholder: '地址 0x…', size: 44 });
      var note = h('input', { type: 'text', placeholder: '观察备注(可不填)' });
      el.appendChild(h('form.toolbar', { onsubmit: function (e) {
        e.preventDefault();
        var bad = ui.addrProblem(addr.value);
        if (bad) { PB.toast(bad, true); return; }
        PB.api('/api/watch', { method: 'POST', body: { wallet: addr.value.trim(), note: note.value.trim() } })
          .then(function () { PB.toast('已加入观察列表'); return PB.reloadLists(); }).then(PB.refresh)
          .catch(function (err) { PB.toast(err.message, true); });
      } }, addr, note, h('button.primary', { type: 'submit' }, '加入观察')));
      // 点一行: 全部市场时去它盈亏最大的那个市场的地址页
      function open(r) {
        if (all && r.markets && r.markets.length) window.location.hash = PB.link('address', r.wallet, { market: r.markets[0][0] });
        else PB.go('address', r.wallet);
      }
      var cols = [
        { label: '地址', key: 'who', cell: function (r) { return ui.who(r.wallet, r.name); } },
        { label: '观察备注', key: 'note', cls: 'hide-s', cell: function (r) {
          return h('span.editable', { title: '点一下修改', onclick: function (e) {
            e.stopPropagation();
            ui.editModal({
              title: '编辑观察备注',
              label: ui.displayName(r.wallet, r.name) || fmt.addr(r.wallet),
              value: r.note || '',
              placeholder: '输入观察备注…',
              maxLen: 120,
              onSave: function (v) {
                return PB.api('/api/watch', { method: 'POST', body: { wallet: r.wallet, note: v.trim() } })
                  .then(function () { PB.toast('观察备注已保存'); return PB.reloadLists(); })
                  .then(PB.refresh);
              }
            });
          } }, r.note || h('span.muted', '添加备注…'));
        } }
      ];
      if (all) {
        cols.push(
          { label: '合计盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return r.pnl == null ? h('span.muted', '没成交') : ui.money(r.pnl); } },
          { label: '主要市场', key: 'mk', num: true, get: function (r) { return r.markets ? r.markets.length : 0; }, cell: function (r) {
            if (!r.markets) return h('span.muted', '–');
            return h('div.chips', r.markets.slice(0, 2).map(function (m) {
              return h('a.chip', { href: PB.link('address', r.wallet, { market: m[0] }), title: m[3] + ' 轮 · 成交额 ' + fmt.money(m[2], 0) }, ui.marketLabel(m[0]) + ' ', h('b.' + PB.tone(m[1]), fmt.signed(m[1], 0)));
            }), r.markets.length > 2 ? h('span.chip.more', { title: r.markets.slice(2).map(function (m) { return ui.marketLabel(m[0]) + ' ' + fmt.signed(m[1], 0); }).join('\n') }, '+' + (r.markets.length - 2) + ' 个市场') : null);
          } });
      } else {
        cols.push(
          { label: '名次', key: 'rank', num: true, get: function (r) { return r.rank; }, cell: function (r) { return r.rank ? fmt.int(r.rank) + ' / ' + fmt.int(d.of) : h('span.muted', '–'); } },
          { label: '盈亏', key: 'pnl', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return r.pnl == null ? h('span.muted', '没成交') : ui.money(r.pnl); } });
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
          return h('button.small', { type: 'button', onclick: function () {
            if (!window.confirm('从观察列表移除 ' + (ui.displayName(r.wallet, r.name) || fmt.addr(r.wallet)) + '? (所有市场都不再观察)')) return;
            PB.api('/api/watch', { method: 'POST', body: { wallet: r.wallet, remove: true } }).then(function () { return PB.reloadLists(); }).then(PB.refresh);
          } }, '移除');
        } });
      el.appendChild(ui.table(cols, d.rows, { id: all ? 'all' : 'cur', sortKey: 'pnl', empty: '还没有观察的地址; 在上面填一个, 或者在地址页点"观察"', rowClick: open }));
    }
  };

  // ---------- 说明 ----------
  views.help = {
    title: '说明',
    load: function (ctx) { return PB.api('/api/status', { signal: ctx.signal }); },
    render: function (ctx, d, el) {
      var e = d.engine;
      el.appendChild(h('div.pagehead', h('h2', '说明'), h('div.pagesub', 'poly ' + PB.meta.version + ' · 时区 ' + PB.meta.tz)));
      el.appendChild(ui.card('后台同步', h('div',
        h('p', e.busy ? '正在: ' + (e.task || '同步') : '空闲(每隔几秒看一次有没有新收盘的轮次)'),
        h('p.muted', '跟着的日期: ' + (e.days || []).join('、') + ' · 已用接口请求 ' + e.requests + ' 次'),
        e.last_error ? h('p.error', '最近一次出错(' + fmt.time(e.last_error_at, true) + '): ' + e.last_error) : null)));
      el.appendChild(ui.card('盈亏怎么算', h('div.prose',
        h('p', '每一轮、每个地址: 盈亏 = 卖出收到的钱 − 买入花的钱 + 结算时手里的份数 × 每份拿回的钱(赢的一边 1 USDC, 输的 0) − 手续费。'),
        h('p', '成交来自 Polymarket Data API(买卖两边都有, 挂单的、吃单的都算); 拆分(split)、合并(merge)不在成交里, 但它们结算时正好值 1 USDC, 不影响盈亏; 赎回就是把份数换成钱, 已经按结算价算进去了。'),
        h('p', '手续费: Polymarket 只收吃单的, 份数 × 费率 × p × (1 − p); 费率按每一轮写的(BTC 5 / 15 分钟和商品、股指、个股、外汇的日涨跌 0.05, 其余 0.01)。成交接口不直接给手续费, 这里是按公式估的。挂单返佣按天另发, 不在这里。'),
        h('p', '一轮算在它开盘那一刻(' + PB.meta.tz + ')所在的那一天。只统计已经结算的轮次; 收盘后一般半分钟左右能看到(偶尔有结算很慢的, 最多等 3 天)。'),
        h('p', '商品、股指、个股、外汇只在交易时段 / 交易日开, 周末、节假日没有轮次。它们的日涨跌开盘、收盘时间以 Polymarket 写的为准: 股指、个股美东 9:30–16:00; 外汇从前一天美东 17:00 起, 周一那轮从上周五算起, 72 小时。'))));
      el.appendChild(ui.card('成交额 / 盘前成交额', h('div.prose',
        h('p', '成交额 = 份数 × 成交价, 买入、卖出都算。一个地址的成交额是它挂单成交的加上吃单成交的; 一个市场(或一轮)的成交额只按吃单那一边算, 每笔撮合算一次(挂单那一边是它的对手, 再算一遍就重复了)。'),
        h('p', '盘前成交额是其中开盘前成交的部分: 成交时间早于这一轮的开盘时刻。涨跌市场开盘前就能挂单、成交, 这部分就是盘前。口径和成交额一样: 地址是挂单 + 吃单, 市场是吃单那一边, 所以比例可以直接和成交额比。'),
        h('p', '列了成交额的表基本都有一列"盘前成交": 排行榜(还有"谁在赚钱")、全部市场、地址页、轮次复盘、单轮、观察列表; 导出的 CSV 里也有一列。点"盘前成交"表头按它从大到小排, 再点一下从小到大; 手机、平板上这一列收起来了, 在表格上面的"排序"里选"盘前成交 降序 / 升序", 这一列会显示出来。'),
        h('p', '全部市场里的"前 10 名占"、"API 用户占"和每个地址的"占全部": 分子是这些地址的成交额(挂单 + 吃单), 分母是所有地址成交额之和(也是两边都算), 所有地址加起来正好 100%。不拿上面只算吃单那一边的"全部成交额"当分母, 不然一笔撮合两边都在分子里时会算两次, 比例偏高、能超过 100%。'),
        h('p.muted', '轮次复盘那一页的"成交额"是 Polymarket 自己给的数, 盘前成交额和它的比例(鼠标停上去看)按我们统计的成交算。'))));
      el.appendChild(ui.card('地址的交易类型', h('div',
        h('p', '排行榜的\"类型\"列、对手方的类型、地址页的\"交易类型\"卡片, 都是按这个地址在所选日期、这个市场里的成交推断它像哪类交易者, 不是平台给的身份。十类从上往下看, 第一条对上的就是:'),
        ui.table([
          { label: '类型', key: 'k', cell: function (k) { return ui.kindTag(k.kind); } },
          { label: '怎么分', key: 'r', cell: function (k) { return k.rule; } },
          { label: '是什么意思', key: 'm', cls: 'hide-s', cell: function (k) { return h('span.muted', k.meaning); } }
        ], ui.styles(), { id: 'help-kinds', limit: 20 }),
        h('p.muted', '至少 30 轮、每一条都离门槛有段距离的是\"很像\"; 不到 30 轮或有的数离门槛很近的是\"比较像\"; 不到 10 轮的标签是虚线, 仅供参考。参与率、有成交的钟点只按它有成交的那几天算。'))));
      el.appendChild(ui.card('钱包类型 / 是不是 API 用户', h('div',
        h('p', '这一项不是推断, 是到 Polygon 链上查的: 成交里的那个地址是普通私钥地址, 还是某种合约钱包。排行榜上带 ', ui.apiTag(), ' 的就是私钥钱包。'),
        ui.table([
          { label: '钱包类型', key: 'k', cell: function (k) { return ui.walletTag(k); } },
          { label: '说明', key: 'm', cell: function (k) { return h('span.muted', ui.walletKinds[k].tip); } }
        ], ['eoa', 'deposit', 'proxy', 'safe', 'contract'], { id: 'help-wallets', limit: 20 }),
        h('p.muted', '能断定的只有私钥钱包: 它肯定是 API 用户。用存款钱包 / 邮箱代理 / Safe 的, 有人在网页上点, 也有人用 API 下单(很多做市商就是), 链上看不出来, 要看它的交易类型(挂单占比、参与率等)自己判断。钱包类型查一次就存进缓存, 新地址后台会接着查, 成交额大的先查。'))));
      el.appendChild(ui.card('快捷键', h('div.prose', h('p', '1–7 换页面 · ← → 前一天 / 后一天 · / 搜索'),
        h('p.muted', '表格: 点表头排序, 再点一下反过来(↓ 降序 / ↑ 升序); 手机、平板上收起来的列在表格上面的"排序"里选。'))));
    }
  };
})();
