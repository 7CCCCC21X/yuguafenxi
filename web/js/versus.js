// 对手方页面 + 按成交价位的盈亏(地址页也用这个小部件)。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt, charts = PB.charts;
  var views = PB.views = PB.views || {};
  var ui = PB.ui = PB.ui || {};

  function relTime(ts, start) {
    var dt = ts - start;
    if (dt < 0) return '开盘前 ' + fmt.dur(-dt);
    return '+' + fmt.dur(dt);
  }
  function spanLabel(ctx) {
    return ctx.d1 === ctx.d2 ? PB.dates.label(ctx.d2) : ctx.d1.slice(5) + ' ~ ' + ctx.d2.slice(5) + '(' + ctx.days + ' 天)';
  }
  function cents(p) { return fmt.price(p); }

  function copyList(wallets, what) {
    if (!wallets.length) { PB.toast('没有可复制的地址', true); return; }
    PB.copyTell(wallets.join('\n'), '已复制 ' + wallets.length + ' 个' + (what || '地址'));
  }

  // ---------- 买入时间分布 (相对开盘) ----------
  // mixed: 这些轮次长短不一, 每段是各轮自己时长的五分之一, 只能按百分比说
  function bucketLabel(id, roundSecs, mixed) {
    if (id === 0) return { label: '盘前 (开盘前)', short: '盘前' };
    if (mixed) {
      var pa = (id - 1) * 20, pb = id * 20;
      return { label: '开盘后 ' + pa + '–' + pb + '% 的时间', short: pa + '–' + pb + '%' };
    }
    var seg = roundSecs > 0 ? roundSecs / 5 : 0;
    if (!seg) return { label: '第 ' + id + ' 段', short: id + '/5' };
    var a = (id - 1) * seg, b = id * seg;
    var fmtEdge = function (sec) {
      if (roundSecs < 300) return Math.round(sec) + '秒';
      if (roundSecs <= 14400) {
        var m = sec / 60;
        return (Math.abs(m - Math.round(m)) < 0.05 ? Math.round(m) : m.toFixed(1)) + '分';
      }
      var hr = sec / 3600;
      return (Math.abs(hr - Math.round(hr)) < 0.05 ? Math.round(hr) : hr.toFixed(1)) + 'h';
    };
    var txt = fmtEdge(a).replace(/(秒|分|h)$/, '') + '–' + fmtEdge(b);
    return { label: '开盘后 ' + txt, short: txt };
  }

  ui.timingBucketLabel = bucketLabel;

  ui.timing = function (d, opts) {
    opts = opts || {};
    var box = h('div.timing');
    var tm = d && d.timing;
    if (!tm || !tm.buy_fills) {
      box.appendChild(ui.empty(d && d.missing ? '逐笔成交还在补拉, 拉完就有' : '这段日期没有买入成交'));
      return box;
    }
    var rs = tm.round_secs || 0;
    var mixed = !!tm.round_secs_mixed;
    var leftStr = function (dt) {
      if (!rs || mixed || dt == null) return '';
      var s = Math.round(dt);
      if (s < 0 || s > rs) return '';
      return ' (距收盘 ' + fmt.span(rs - s) + ')';
    };
    var bits = [
      '平均买入点 ' + fmt.rel(tm.avg_dt) + leftStr(tm.avg_dt),
      '中位 ' + fmt.rel(tm.median_dt)
    ];
    if (tm.p25_dt != null && tm.p75_dt != null && Math.round(tm.p25_dt) !== Math.round(tm.p75_dt)) {
      bits.push('主要集中 ' + fmt.rel(tm.p25_dt) + ' ~ ' + fmt.rel(tm.p75_dt));
    }
    if (tm.pre_usd > 0 && tm.live_usd > 0 && tm.live_avg_dt != null) {
      bits.push('盘中均点 ' + fmt.rel(tm.live_avg_dt) + leftStr(tm.live_avg_dt));
    }
    if (tm.first_median_dt != null) {
      bits.push('首笔中位 ' + fmt.rel(tm.first_median_dt));
    }
    box.appendChild(h('p.lvline', bits.join(' · ')));

    var mem = ui.pageMem('timing');
    var mode = mem.mode || 'vol'; // 'vol' | 'pnl'
    var activeBucket = opts.activeBucket != null ? opts.activeBucket : null;
    var chartTitle = h('span.muted.small');
    var chartBox = h('div');
    var buckets = tm.buckets || [];
    function drawChart() {
      chartBox.innerHTML = '';
      var clickHint = opts.onPickBucket ? ' · 点击柱子筛选下方轮次' : '';
      chartTitle.textContent = mode === 'vol'
        ? '各时段买入额分布 (盘前 + 盘中 5 等分' + clickHint + ')'
        : '各时段买入盈亏分布 (不含手续费' + clickHint + ')';
      var items = buckets.map(function (b) {
        var lb = bucketLabel(b.id, rs, mixed);
        var isSel = activeBucket === b.id;
        var hasSel = activeBucket != null;
        var tip = !b.fills
          ? [lb.label, '这个时段没有买入']
          : [
              lb.label,
              '买入 ' + fmt.money(b.usd, 0) + ' USDC (占 ' + ui.share(b.usd, tm.buy_usd) + ')',
              '盈亏 ' + fmt.signed(b.pnl) + ' (收益率 ' + fmt.pct(b.pnl, b.usd) + ')',
              '押对 ' + fmt.pct(b.win, b.shares) + ' · ' + b.rounds + ' 轮 / ' + b.fills + ' 笔',
              opts.onPickBucket ? (isSel ? '再次点击取消时段筛选' : '点击筛选该时段买入的轮次') : null
            ].filter(Boolean);
        return {
          label: lb.label,
          short: lb.short,
          value: mode === 'vol' ? b.usd : b.pnl,
          active: isSel,
          dim: !b.fills || (hasSel && !isSel),
          tip: tip,
          onclick: opts.onPickBucket && b.fills ? function () {
            activeBucket = isSel ? null : b.id;
            drawChart();
            opts.onPickBucket(activeBucket);
          } : null
        };
      });
      chartBox.appendChild(charts.bars(items, { kind: mode === 'vol' ? 'vol' : 'pnl', height: 170, maxLabels: 6, touchTipFirst: true }));
    }
    function mkModeSeg() {
      return ui.seg([['vol', '按买入额'], ['pnl', '按盈亏']], mode, function (v) {
        mode = mem.mode = v;
        var n = mkModeSeg(); modeSeg.replaceWith(n); modeSeg = n;
        drawChart();
      });
    }
    var modeSeg = mkModeSeg();
    box.appendChild(h('div.lvchartbar', chartTitle, modeSeg));
    box.appendChild(chartBox);
    drawChart();
    box.appendChild(h('p.muted',
      '共统计 ' + fmt.int(tm.buy_rounds) + ' 轮 / ' + fmt.int(tm.buy_fills) + ' 笔买入 (' + fmt.money(tm.buy_usd, 0) + ' USDC)。' +
      '平均买入点按买入金额加权计算(负数/盘前 = 开盘前成交, + = 开盘后成交); 中位买入点指累计买入额过半的时刻, 不易受极早盘前挂单拉偏。' +
      (mixed ? '这些轮次长短不一(比如外汇周一那轮开 72 小时、股指提前收盘), 盘中按每一轮自己时长的五分之一分段。' : '')));
    return box;
  };

  // ---------- 按成交价位的盈亏 ----------
  // d: /api/versus 的结果(levels / levels_split / summary)
  ui.levels = function (d, opts) {
    opts = opts || {};
    var box = h('div.levels');
    var byImpact = function (a, b) {
      var da = Math.abs(b.pnl || 0) - Math.abs(a.pnl || 0);
      return da || ((b.usd || 0) - (a.usd || 0)) || ((a.p || 0) - (b.p || 0));
    };
    var merged = (d.levels || []).slice().sort(byImpact);
    var split = (d.levels_split || []).slice().sort(byImpact);
    if (!merged.length) { box.appendChild(ui.empty(d.missing ? '逐笔成交还在补拉, 拉完就有' : '没有成交')); return box; }
    var buys = merged.filter(function (l) { return l.buy; });
    var sells = merged.filter(function (l) { return !l.buy; });
    // 一句话: 哪些价位接的赚钱、哪些亏
    var narrow = window.innerWidth < 640, top = narrow ? 3 : 6;
    function part(list, label) {
      if (!list.length) return null;
      var shown = list.slice(0, top).map(function (l) { return cents(l.p) + ' ' + fmt.signed(l.pnl); }).join('、');
      return label + ': ' + shown + (list.length > top ? ' 等 ' + list.length + ' 个' : '');
    }
    var good = buys.filter(function (l) { return l.pnl > 0.005; }).sort(function (a, b) { return b.pnl - a.pnl; });
    var bad = buys.filter(function (l) { return l.pnl < -0.005; }).sort(function (a, b) { return a.pnl - b.pnl; });
    var bits = [part(good, '接了赚钱的价位'), part(bad, '接了亏钱的价位')].filter(Boolean);
    if (sells.length) bits.push('卖出的 ' + sells.length + ' 个价位另算, 合计 ' + fmt.signed(sells.reduce(function (a, l) { return a + l.pnl; }, 0)));
    box.appendChild(h('p.lvline', bits.join(' · ') || '买入的价位都不赚不亏'));

    // 表格与图表联动状态(选过的按这一页记住, 后台刷新重画时还在)
    var mem = ui.pageMem('levels');
    var mode = PB.store.get('lvmode', 'merged');
    var sideFilter = mem.side || '';   // '' | 'buy' | 'sell'
    var rangeFilter = mem.range || null; // { lo, hi, side, was: 点柱子之前选的是全部、买入还是卖出 }
    // 不看这一段价位了: 点柱子时跟着换的"买入 / 卖出"也还原
    function clearRange() {
      if (!rangeFilter) return;
      sideFilter = rangeFilter.was || '';
      rangeFilter = null;
      syncSideSeg();
    }
    var chartSide = mem.chart && (mem.chart === 'sell' ? sells : buys).length ? mem.chart : buys.length > 0 ? 'buy' : 'sell';
    var chartSrc = function () { return chartSide === 'sell' ? sells : buys; };
    var step = mem.step || (chartSrc().length > 24 ? 5 : 1);
    var chartTitle = h('span.muted.small');
    var chartBox = h('div');
    var rangeChipBox = h('span');
    var sideSeg = null;
    var tableBox = h('div');

    function syncSideSeg() {
      if (!sideSeg) return;
      var n = mkSideSeg(); sideSeg.replaceWith(n); sideSeg = n;
    }

    function drawChart() {
      chartBox.innerHTML = '';
      var src = chartSrc();
      var sideWord = chartSide === 'sell' ? '卖出' : '买入';
      chartTitle.textContent = sideWord + '价位盈亏分布 (0¢–100¢ 线性刻度 · 点击柱子筛选下表)';
      if (!src.length) {
        chartBox.appendChild(ui.empty('没有' + sideWord + '成交'));
        return;
      }
      var nBuckets = Math.round(100 / step);
      var buckets = [];
      for (var i = 0; i < nBuckets; i++) {
        buckets.push({ lo: i * step, hi: (i + 1) * step, shares: 0, usd: 0, pnl: 0, win: 0, rounds: 0, levels: 0, p0: 0 });
      }
      src.forEach(function (l) {
        var c = Math.round(l.p * 1000) / 10;
        var idx = Math.floor(c / step);
        if (idx < 0) idx = 0;
        if (idx >= nBuckets) idx = nBuckets - 1;
        var b = buckets[idx];
        if (!b.levels) b.p0 = l.p;
        b.shares += l.shares || 0;
        b.usd += l.usd || 0;
        b.pnl += l.pnl || 0;
        b.win += l.win || 0;
        b.rounds += l.rounds || 0;
        b.levels++;
      });
      var items = buckets.map(function (b) {
        var rangeLabel = step === 1 ? b.lo + '¢' : b.lo + '–' + b.hi + '¢';
        var isSel = !!(rangeFilter && rangeFilter.side === chartSide && rangeFilter.lo === b.lo && rangeFilter.hi === b.hi);
        var hasRange = !!(rangeFilter && rangeFilter.side === chartSide);
        var tip;
        if (!b.levels) {
          tip = ['价位 ' + rangeLabel + ' ' + sideWord, step === 1 ? '这个价位没有' + sideWord : '这个价位段没有' + sideWord];
        } else {
          var head = '价位 ' + (step === 1 && b.levels === 1 ? cents(b.p0) : b.lo + '–' + b.hi + '¢') + ' ' + sideWord;
          var tail = b.levels === 1 ? (b.rounds + ' 轮') : (b.levels + ' 个价位');
          tip = [
            head,
            fmt.shares(b.shares) + ' 份 · ' + (chartSide === 'sell' ? '卖出额 ' : '花费 ') + fmt.money(b.usd),
            '盈亏 ' + fmt.signed(b.pnl) + ' (收益率 ' + fmt.pct(b.pnl, b.usd) + ')',
            '押对 ' + fmt.pct(b.win, b.shares) + ' · ' + tail,
            isSel ? '再次点击取消筛选' : '点击筛选该价位段'
          ];
        }
        return {
          label: rangeLabel,
          short: b.lo + '¢',
          value: b.pnl,
          tip: tip,
          active: isSel,
          dim: hasRange && !isSel,
          onclick: b.levels ? function () {
            if (isSel) {
              clearRange();
            } else {
              rangeFilter = { lo: b.lo, hi: b.hi, side: chartSide, was: rangeFilter ? rangeFilter.was : sideFilter };
              sideFilter = chartSide;
              syncSideSeg();
            }
            drawChart();
            drawTable();
          } : null
        };
      });
      chartBox.appendChild(charts.bars(items, { height: 175, maxLabels: step === 5 ? 20 : 10, touchTipFirst: true }));
    }

    if (buys.length > 0 || sells.length > 0) {
      function mkStepSeg() {
        return ui.seg([[5, '5¢ 档'], [1, '1¢ 档']], step, function (v) {
          step = mem.step = v;
          clearRange();
          var n = mkStepSeg(); stepSeg.replaceWith(n); stepSeg = n;
          drawChart();
          drawTable();
        });
      }
      var stepSeg = mkStepSeg();
      var chartSideSeg = null;
      if (buys.length > 0 && sells.length > 0) {
        var mkChartSideSeg = function () {
          return ui.seg([['buy', '买入 (' + buys.length + ')'], ['sell', '卖出 (' + sells.length + ')']], chartSide, function (v) {
            chartSide = mem.chart = v;
            if (rangeFilter && rangeFilter.side !== v) clearRange();
            var n = mkChartSideSeg(); chartSideSeg.replaceWith(n); chartSideSeg = n;
            drawChart();
            drawTable();
          });
        };
        chartSideSeg = mkChartSideSeg();
      }
      box.appendChild(h('div.lvchartbar', chartTitle, h('span.chartctrl', chartSideSeg, stepSeg)));
      box.appendChild(chartBox);
    }

    function drawTable() {
      mem.side = sideFilter;
      mem.range = rangeFilter;
      tableBox.innerHTML = '';
      rangeChipBox.innerHTML = '';
      if (rangeFilter) {
        rangeChipBox.appendChild(h('span.chip',
          '价位 ' + rangeFilter.lo + '–' + rangeFilter.hi + '¢ (' + (rangeFilter.side === 'sell' ? '卖出' : '买入') + ') ',
          h('button.cp-more', { type: 'button', onclick: function () { clearRange(); drawChart(); drawTable(); } }, '✕')));
      }
      var rows = (mode === 'split' ? split : merged).filter(function (l) {
        if (sideFilter === 'buy' && !l.buy) return false;
        if (sideFilter === 'sell' && l.buy) return false;
        if (rangeFilter) {
          if (rangeFilter.side === 'buy' && !l.buy) return false;
          if (rangeFilter.side === 'sell' && l.buy) return false;
          var c = Math.round(l.p * 1000) / 10;
          if (c < rangeFilter.lo) return false;
          if (rangeFilter.hi >= 100 ? c > 100 : c >= rangeFilter.hi) return false;
        }
        return true;
      });
      var cols = [
        { label: '价位', key: 'p', num: true, get: function (l) { return l.p; }, cell: function (l) { return cents(l.p); } },
        { label: '买卖', key: 'b', cell: function (l) {
          return h('span', l.buy ? '买' : h('span.muted', '卖'), l.o == null ? null : h('span.tag.' + (l.o === 0 ? 'up' : 'down'), l.o === 0 ? 'Up' : 'Down'));
        } },
        { label: '份数', key: 'n', num: true, get: function (l) { return l.shares; }, cell: function (l) { return fmt.shares(l.shares); } },
        { label: '金额', key: 'u', num: true, get: function (l) { return l.usd; }, cell: function (l) { return fmt.money(l.usd); } },
        { label: '结算时值', key: 'v', num: true, cls: 'hide-s', get: function (l) { return l.value; }, cell: function (l) { return fmt.money(l.value); }, tip: '押对的一份 1 USDC, 押错的 0' },
        { label: '盈亏', key: 'pnl', num: true, get: function (l) { return l.pnl; }, cell: function (l) { return ui.money(l.pnl); } },
        { label: '收益率', key: 'r', num: true, cls: 'hide-s', get: function (l) { return l.usd ? l.pnl / l.usd : 0; }, cell: function (l) { return fmt.pct(l.pnl, l.usd); } },
        { label: '押对', key: 'w', num: true, cls: 'hide-m', get: function (l) { return l.shares ? l.win / l.shares : 0; }, cell: function (l) { return fmt.pct(l.win, l.shares); }, tip: '结算时押对的份数占比' },
        { label: '轮数', key: 'k', num: true, cls: 'hide-m', get: function (l) { return l.rounds; }, cell: function (l) { return String(l.rounds); } },
        { label: '挂单占比', key: 'm', num: true, cls: 'hide-m', get: function (l) { return l.shares ? l.maker / l.shares : 0; }, cell: function (l) { return fmt.pct(l.maker, l.shares); } }
      ];
      tableBox.appendChild(ui.table(cols, rows, { id: 'lv-' + mode, limit: opts.limit || 60, note: '默认按盈亏影响(|盈亏|)从大到小排; 点表头可按价位、金额或收益率重排', empty: '该筛选条件下没有成交价位' }));
    }
    function mkSideSeg() {
      return ui.seg([['', '全部'], ['buy', '买入'], ['sell', '卖出']], sideFilter, function (v) {
        sideFilter = v;
        if (rangeFilter && v && rangeFilter.side !== v) rangeFilter = null;
        if (rangeFilter) rangeFilter.was = v;
        syncSideSeg();
        drawChart();
        drawTable();
      });
    }
    if (buys.length > 0 && sells.length > 0) sideSeg = mkSideSeg();
    function mkSeg() {
      return ui.seg([['merged', '不分方向'], ['split', '分 Up / Down']], mode, function (v) {
        mode = v; PB.store.set('lvmode', v);
        var n = mkSeg(); seg.replaceWith(n); seg = n; drawTable();
      });
    }
    var seg = mkSeg();
    box.appendChild(h('div.lvbar', h('div.lvbar-left', sideSeg, rangeChipBox), seg));
    box.appendChild(tableBox);
    if (buys.length > 0 || sells.length > 0) drawChart();
    drawTable();
    var s = d.summary;
    box.appendChild(h('p.muted', '对账: 各价位的输赢合计 ', ui.money(s.level_pnl), ' · 这 ' + d.rounds + ' 轮的净盈亏 ', ui.money(s.net_pnl),
      ' · 差 ', fmt.money(s.level_pnl - s.net_pnl), '(估算的手续费 ' + fmt.money(s.fee) + ')。',
      '价位是它这一笔的成交价; 吃单时按吃到的每一笔挂单折成它自己这一边的价格。'));
    return box;
  };

  // ---------- 对手方 ----------
  function cpRows(d) { return d.cps || []; }

  views.versus = {
    title: '对手方',
    load: function (ctx) {
      if (!ctx.arg) return Promise.resolve(null);
      return PB.api('/api/versus?' + PB.qs({ wallet: ctx.arg, market: ctx.market, end: ctx.end, days: ctx.days, slug: ctx.params.r || '' }), { signal: ctx.signal }).catch(function (e) {
        if (!PB.badAsk(e)) throw e;
        return { error: e.message };
      });
    },
    render: function (ctx, d, el) {
      el.appendChild(ui.lookupForm('versus', ctx.arg, '查对手方'));
      if (d && d.error) { el.appendChild(ui.lookupError(ctx.arg, d.error, function (w) { return PB.link('versus', w); })); return; }
      if (!d) {
        var quick = ui.quickWallets ? ui.quickWallets('versus') : null;
        if (quick) el.appendChild(quick);
        el.appendChild(ui.card('对手方是什么', h('div.prose',
          h('p', '每一笔成交都正好有两方: 吃单的一方, 和被它吃到的挂单。一个地址吃单时, 对手是被它吃到的每一笔挂单的主人; 它的挂单被吃时, 对手就是吃单的那个人。'),
          h('p', '"输赢"是按结算结果算的、它对这一个对手的盈亏(不含手续费)。两方之间是零和的: 它赢的正好是对手输的。把它对所有对手的输赢加起来, 再减去手续费, 就是它的净盈亏。'),
          h('p', '在上面填一个地址(支持直接粘贴 Polymarket 主页链接); 也可以在地址页点"对手方", 或者在地址页每一轮后面点"对手方"只看那一轮。'))));
        return;
      }
      if (d.wallet !== ctx.arg) PB.replaceArg(d.wallet);
      if (PB.rememberWallet) PB.rememberWallet(d.wallet, d.name);
      var round = d.round;
      if (round && round.market !== ctx.market && PB.hasMarket(round.market)) PB.setMarketQuiet(round.market);
      if (round) PB.setDayQuiet(PB.dayOf(round.start_ts));
      var label = ui.displayName(d.wallet, d.name) || fmt.addr(d.wallet);
      var tab = ctx.params.v === 'lv' ? 'lv' : 'cp';
      var s = d.summary;
      var sub = round
        ? [ui.marketLabel(round.market) + ' · ' + fmt.range(round.start_ts, round.end_ts, true) + ' 这一轮 ', ui.winnerTag(round.winner)]
        : [ui.marketLabel(d.market) + ' · ' + spanLabel(ctx)];
      var copyAddr = h('code.copy', { title: '点一下复制完整地址' }, fmt.addr(d.wallet));
      ui.makeKeyClickable(copyAddr, function () { PB.copyTell(d.wallet, '地址已复制'); });
      el.appendChild(h('div.pagehead',
        h('h2', label, ' 的对手方'),
        h('div.pagesub', sub, ' · ', copyAddr, ' ', ui.profileLink(d.wallet)),
        h('div.headbtns',
          ui.seg([['cp', '对手方'], ['lv', '按价位']], tab, function (v) { PB.setParams({ v: v === 'cp' ? '' : v }, true, true); }),
          h('span.btn-sep'),
          h('a.button', { href: PB.link('address', d.wallet), onclick: ui.backOr(function (from) { return from.indexOf('#/address/' + d.wallet) === 0; }) }, '地址页'),
          round ? h('a.button', { href: PB.link('round', round.slug) }, '这一轮') : null,
          round ? h('a.button', { href: PB.link('versus', d.wallet, { end: round.day, days: 1 }) }, '它这一天的全部对手方') : null)));
      if (!round) el.appendChild(ui.progress(d.progress, ui.marketLabel(d.market)));
      if (d.missing) {
        var isOff = !!(PB.meta && PB.meta.offline);
        el.appendChild(h('div.progress' + (isOff ? '' : '.busy'), h('span', '还有 ' + d.missing + ' 轮的逐笔成交没存下来(老版本的缓存, 或者存的数据坏了), ',
          isOff ? '离线模式不自动补拉' : ui.whenLive('后台正在补拉', '后台恢复以后会补拉'), '; 下面先按已有的 ' + d.rounds + ' 轮算' + (isOff ? '' : ', 补完会自己更新'))));
      }
      if (!d.rounds && !d.missing) {
        var none = round ? '没有统计到它这一轮的成交' : ui.noRounds(d.market, d.progress) || '这个地址在所选日期、这个市场没有统计到的成交';
        el.appendChild(ui.card(null, round ? ui.empty(none) : ui.otherDays(ctx, none)));
        return;
      }
      var flatCp = s.cps - s.win - s.lose;
      el.appendChild(h('div.stats',
        ui.stat('对手', fmt.int(s.cps), '它赢 ' + fmt.int(s.win) + ' 个 · 输 ' + fmt.int(s.lose) + ' 个' + (flatCp > 0 ? ' · ' + fmt.int(flatCp) + ' 个持平' : '')),
        ui.stat('对各个对手的输赢合计', ui.money(s.vs_pnl), '不含手续费', 'big'),
        ui.stat('净盈亏', ui.money(s.net_pnl), '差 ' + fmt.money(s.vs_pnl - s.net_pnl) + ' ≈ 手续费 ' + fmt.money(s.fee)),
        ui.stat('成交额', fmt.money(s.volume, 0), s.self_volume ? '其中自成交 ' + fmt.money(s.self_volume, 0) : (round ? null : d.rounds + ' 轮'))));
      if (tab === 'lv') {
        el.appendChild(ui.card('按成交价位的盈亏', ui.levels(d, { limit: 200 })));
        return;
      }
      var rows = cpRows(d);
      var others = rows.filter(function (r) { return !r.self; });
      // 点一行: 换成这个对手的对手方页
      function goCp(r) { if (!r.self) PB.go('versus', r.wallet, round ? { r: round.slug } : null); }
      function cpHref(r) { return PB.link('versus', r.wallet, round ? { params: { r: round.slug } } : undefined); }
      // 赚得最多 / 输得最多
      function topCard(title, list, what) {
        return ui.card(title, list.length ? ui.table([
          { label: '对手', key: 'w', cell: function (r) { return ui.who(r.wallet, r.name); } },
          { label: '类型', key: 'k', cls: 'hide-s', cell: function (r) { return ui.kindTag(r.kind, r.lv); } },
          { label: '输赢', key: 'p', num: true, cell: function (r) { return ui.money(r.pnl); } },
          { label: '成交额', key: 'v', num: true, cls: 'hide-s', cell: function (r) { return fmt.money(r.volume, 0); } }
        ], list.slice(0, 8), { id: 'top-' + what + '-' + title, rowClick: goCp, rowHref: cpHref }) : ui.empty('没有'),
        h('button.small', { type: 'button', title: '按输赢的金额从大到小, 一行一个', onclick: function () { copyList(list.map(function (r) { return r.wallet; }), what); } }, '复制全部 ' + list.length + ' 个'));
      }
      var winners = others.filter(function (r) { return r.pnl > 0.005; }).sort(function (a, b) { return b.pnl - a.pnl; });
      var losers = others.filter(function (r) { return r.pnl < -0.005; }).sort(function (a, b) { return a.pnl - b.pnl; });
      el.appendChild(h('div.cols', topCard('它从谁身上赚得最多', winners, '对手'), topCard('它输给谁最多', losers, '对手')));
      // 按类型
      var kindSel = ctx.params.t || '';
      var typesBox = null;
      var q = ctx.params.q || '', f = ctx.params.f || '', onlyWatch = ctx.params.w === '1';
      var search = h('input.search', { type: 'search', placeholder: '找对手: 地址 / 名字', value: q });
      var fSel = h('select', {}, [['', '全部'], ['win', '它赢的'], ['lose', '它输的']].map(function (o) { return h('option', { value: o[0], selected: o[0] === f }, o[1]); }));
      var kinds = (d.types || []).map(function (t) { return t.kind; });
      var tSel = h('select', {}, [h('option', { value: '' }, '全部类型')].concat(kinds.map(function (k) { return h('option', { value: k, selected: k === kindSel }, ui.styleName(k)); })));
      var wBox = h('label.check', h('input', { type: 'checkbox', checked: onlyWatch }), ' 只看观察列表');
      var filterStat = h('span.filter-stat.muted');
      var resetBtn = h('button.small', { type: 'button', onclick: function () {
        search.value = '';
        fSel.value = '';
        tSel.value = '';
        wBox.firstChild.checked = false;
        onFilter();
      } }, '重置筛选');
      var tableBox = h('div');
      var current = [];
      var tbl = null;
      function filtered() {
        var qq = search.value.trim().toLowerCase();
        return rows.filter(function (r) {
          if (fSel.value === 'win' && !(r.pnl > 0.005)) return false;
          if (fSel.value === 'lose' && !(r.pnl < -0.005)) return false;
          if (tSel.value && r.kind !== tSel.value) return false;
          if (wBox.firstChild.checked && !PB.watched[r.wallet]) return false;
          if (qq) {
            var nm = ((PB.remarks[r.wallet] || '') + ' ' + (r.name || '')).toLowerCase();
            if (r.wallet.indexOf(qq) < 0 && nm.indexOf(qq) < 0) return false;
          }
          return true;
        });
      }
      function drawTypes(activeKind) {
        if (!typesBox || !d.types || !d.types.length) return;
        typesBox.innerHTML = '';
        typesBox.appendChild(ui.table([
          { label: '对手的类型', key: 'k', cell: function (t) { return h('span.nw', ui.kindTag(t.kind), t.kind === activeKind ? h('span.tag.cur', '正在看') : null); } },
          { label: '对手', key: 'n', cls: 'hide-s', num: true, get: function (t) { return t.n; }, cell: function (t) { return fmt.int(t.n); } },
          { label: '成交额', key: 'v', num: true, get: function (t) { return t.volume; }, cell: function (t) { return fmt.money(t.volume, 0) + ' (' + fmt.pct(t.volume, s.volume - s.self_volume) + ')'; } },
          { label: '它的输赢', key: 'p', num: true, get: function (t) { return t.pnl; }, cell: function (t) { return ui.money(t.pnl); } },
          { label: '赢 / 输', key: 'wl', cell: function (t) { return h('span.nw', t.win + ' / ' + t.lose); } }
        ], d.types, { id: 'types', rowClick: function (t) {
          tSel.value = t.kind === tSel.value ? '' : t.kind;
          onFilter();
        } }));
      }
      if (d.types && d.types.length) {
        typesBox = h('div');
        drawTypes(tSel.value);
        el.appendChild(ui.card('对各类交易者的输赢', h('div',
          typesBox,
          h('p.muted', '对手像哪类交易者, 和排行榜的"类型"列是同一个判断(按对手自己在这个市场、这段日期里的成交行为推断); 排行榜里没有它的算"没判断出来" · 点一行, 下面的表只看这一类'))));
      }
      var cols = [
        { label: '对手', key: 'who', cell: function (r) { return ui.who(r.wallet, r.name); } },
        { label: '类型', key: 'k', cls: 'hide-s', get: function (r) { return ui.styleOrder(r.kind); }, num: false, cell: function (r) { return ui.kindTag(r.kind, r.lv); }, tip: '对手像哪类交易者, 和排行榜的"类型"列是同一个判断' },
        { label: '它的输赢', key: 'p', num: true, get: function (r) { return r.pnl; }, cell: function (r) { return ui.money(r.pnl); } },
        { label: '份额', key: 'sh', num: true, get: function (r) { return r.shares; }, cell: function (r) { return fmt.shares(r.shares); }, tip: '它俩成交了多少份' },
        { label: '成交额', key: 'v', num: true, get: function (r) { return r.volume; }, cell: function (r) { return fmt.money(r.volume, 0); } },
        { label: '笔数', key: 'n', num: true, cls: 'hide-m', get: function (r) { return r.n; }, cell: function (r) { return String(r.n); } },
        { label: '它吃单占比', key: 'tk', num: true, cls: 'hide-m', get: function (r) { return r.volume ? r.taker / r.volume : 0; }, cell: function (r) { return fmt.pct(r.taker, r.volume); } },
        { label: '它买入', key: 'b', num: true, cls: 'hide-m', get: function (r) { return r.buy; }, cell: function (r) { return fmt.money(r.buy, 0); } },
        { label: '它卖出', key: 's', num: true, cls: 'hide-m', get: function (r) { return r.sell; }, cell: function (r) { return fmt.money(r.sell, 0); } },
        round
          ? { label: '时间', key: 't', num: true, cls: 'hide-s', get: function (r) { return r.first_ts; }, cell: function (r) {
            var a = relTime(r.first_ts, round.start_ts), b = relTime(r.last_ts, round.start_ts);
            return h('span', { title: fmt.time(r.first_ts, true, true) + ' – ' + fmt.time(r.last_ts, true, true) }, a === b ? a : a + ' – ' + b);
          } }
          : { label: '轮数', key: 'r', num: true, cls: 'hide-s', get: function (r) { return r.rounds; }, cell: function (r) { return String(r.rounds); } },
        { label: '对手自己的盈亏', key: 'cp', num: true, cls: 'hide-m', get: function (r) { return r.cp_pnl; }, cell: function (r) { return r.cp_pnl == null ? h('span.muted', '–') : ui.money(r.cp_pnl); }, tip: '对手在这个市场、这段日期里的总盈亏' },
        { label: '', key: 'piv', cls: 'hide-s', cell: function (r) {
          return r.self ? null : h('a.small.button', { href: cpHref(r), title: '切到这个对手的对手方视角' }, '看对手');
        } }
      ];
      function draw() {
        current = filtered();
        var active = !!(search.value.trim() || fSel.value || tSel.value || wBox.firstChild.checked);
        filterStat.textContent = active ? '筛出 ' + fmt.int(current.length) + ' / ' + fmt.int(rows.length) + ' 个' : '';
        filterStat.hidden = !active;
        resetBtn.hidden = !active;
        tableBox.innerHTML = '';
        tbl = ui.table(cols, current, { id: 'cps', limit: 200, sortKey: 'sh', rowClick: goCp, rowHref: cpHref, empty: '没有符合条件的对手' });
        tableBox.appendChild(tbl);
      }
      function onFilter() {
        PB.setParams({ q: search.value.trim(), f: fSel.value, t: tSel.value, w: wBox.firstChild.checked ? '1' : '' });
        drawTypes(tSel.value);
        draw();
      }
      // 打字时等停下 300ms 再筛、再改地址栏(每个键都改地址栏, Safari 30 秒超过 100 次会报错); 页面换掉了就不做
      var searchTimer = null;
      if (PB.onCleanup) PB.onCleanup(function () { clearTimeout(searchTimer); });
      search.addEventListener('input', function () { clearTimeout(searchTimer); searchTimer = setTimeout(function () { if (!el.isConnected) return; onFilter(); }, 300); });
      fSel.addEventListener('change', onFilter);
      tSel.addEventListener('change', onFilter);
      wBox.firstChild.addEventListener('change', onFilter);
      var copyBtn = h('button', { type: 'button', title: '当前筛选出来的全部对手(自成交不算), 一行一个', onclick: function () {
        copyList(current.filter(function (r) { return !r.self; }).map(function (r) { return r.wallet; }), '对手');
      } }, '复制地址');
      var csvBtn = h('button', { type: 'button', onclick: function () {
        var head = ['地址', '备注名', '昵称', '类型', '它的输赢', '份额', '成交额', '笔数', '它吃单成交额', '它买入', '它卖出', round ? '首笔' : '轮数', '对手自己的盈亏'];
        var out = [head].concat(current.map(function (r) {
          return [r.wallet, PB.remarks[r.wallet] || '', r.name || '', ui.styleName(r.kind) + (r.lv === 'weak' ? '(仅供参考)' : ''), r.pnl, r.shares, r.volume, r.n, r.taker, r.buy, r.sell, round ? fmt.time(r.first_ts, true, true) : r.rounds, r.cp_pnl == null ? '' : r.cp_pnl];
        }));
        var tag = round ? round.slug : d.market + '_' + d.from + (d.from === d.to ? '' : '_' + d.to);
        ui.downloadCsv('对手方_' + d.wallet.slice(0, 10) + '_' + tag + '.csv', out);
      } }, '导出 CSV');
      draw();
      el.appendChild(ui.card('全部对手 (' + fmt.int(rows.length) + (rows.length < s.cps + (s.self_volume ? 1 : 0) ? ', 只列成交额最大的这些' : '') + ')',
        h('div', h('div.toolbar', search, fSel, tSel, wBox, filterStat, resetBtn, h('span.grow'), copyBtn, csvBtn), tableBox)));
      if (s.unmatched > 0.01) el.appendChild(h('p.muted', '有 ' + fmt.money(s.unmatched) + ' USDC 的成交接口里缺了另一方的记录, 对不上对手(算在价位里, 不算在对手里)。'));
    }
  };
})();
