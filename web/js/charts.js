// 图: 柱状图(每天、每小时的盈亏 / 成交额)、折线(累计盈亏)、单轮的成交价走势。都是手画的 SVG。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  var NS = 'http://www.w3.org/2000/svg';
  var gid = 0;

  function s(tag, attrs, kids) {
    var el = document.createElementNS(NS, tag);
    Object.keys(attrs || {}).forEach(function (k) { if (attrs[k] != null) el.setAttribute(k, attrs[k]); });
    (kids || []).forEach(function (c) { if (c) el.appendChild(typeof c === 'string' ? document.createTextNode(c) : c); });
    return el;
  }

  // 好看的刻度
  function ticks(min, max, count) {
    if (min === max) { max = min + 1; }
    var span = max - min, raw = span / Math.max(1, count);
    var mag = Math.pow(10, Math.floor(Math.log10(raw)));
    var step = [1, 2, 2.5, 5, 10].map(function (m) { return m * mag; }).filter(function (x) { return x >= raw; })[0] || mag * 10;
    var out = [];
    // 刻度把数据全包住: 第一个 ≤ min, 最后一个 ≥ max(最高的柱子顶上留一点空)
    var lo = Math.floor(min / step + 1e-9) * step, hi = Math.ceil(max / step - 1e-9) * step;
    for (var v = lo; v <= hi + step * 1e-9; v += step) out.push(Math.abs(v) < step * 1e-9 ? 0 : v);
    return out;
  }

  // 统一 Y 轴刻度格式: 0 永远显示 "0", 大数用万/亿缩写, 其余按整组刻度的小数位对齐
  function tickFmt(v, tk) {
    if (Math.abs(v) < 1e-9) return '0';
    if (Math.abs(v) >= 1e4) return fmt.compact(v);
    var dec = 0;
    if (tk && tk.length) {
      var allInt = tk.every(function (x) { return Math.abs(x - Math.round(x)) < 1e-6; });
      if (!allInt) {
        var allOne = tk.every(function (x) { return Math.abs(x * 10 - Math.round(x * 10)) < 1e-6; });
        dec = allOne ? 1 : 2;
      }
    }
    return fmt.money(v, dec);
  }

  function tipBox() {
    var t = document.getElementById('charttip');
    if (!t) {
      t = h('div.charttip');
      t.id = 'charttip';
      document.body.appendChild(t);
      // 触屏: 点到柱子、曲线以外的地方, 或者一滑动就收起来
      document.addEventListener('pointercancel', hideTip);
      window.addEventListener('scroll', hideTip, { passive: true });
      document.addEventListener('pointerdown', function (e) {
        if (!e.target || !e.target.closest || !e.target.closest('svg.chart rect, svg.chart circle, .charttip')) hideTip();
      });
    }
    return t;
  }
  var tipOff = null;   // 提示收起来时一起收的东西(曲线上的竖线)
  // act: 触屏上框里写着"点击……"的, 点框和再点一下图是一回事
  function showTip(evt, lines, off, act) {
    if (tipOff && tipOff !== off) tipOff();
    tipOff = off || null;
    var t = tipBox();
    t.innerHTML = '';
    t.onclick = act ? function () { hideTip(); act(); } : null;
    t.classList.toggle('tap', !!act);
    lines.forEach(function (l, i) { t.appendChild(h(i === 0 ? 'b' : 'div', l)); });
    t.style.display = 'block';
    var x = evt.clientX + 14, y = evt.clientY + 14;
    var w = t.offsetWidth, hh = t.offsetHeight;
    if (x + w > window.innerWidth - 8) x = evt.clientX - w - 14;
    if (y + hh > window.innerHeight - 8) y = evt.clientY - hh - 14;
    if (x < 8) x = 8;
    if (y < 8) y = 8;
    t.style.left = x + 'px'; t.style.top = y + 'px';
  }
  function hideTip() {
    var t = document.getElementById('charttip');
    if (t) t.style.display = 'none';
    if (tipOff) { tipOff(); tipOff = null; }
  }
  function tipShown() { var t = document.getElementById('charttip'); return !!t && t.style.display === 'block'; }

  // 图的宽度(SVG 坐标): 跟着容器真实宽度走(上限 1280), 让 1 个单位差不多就是 1 像素,
  // 宽屏不拉糊字体, 手机上刻度字也清晰可读
  function chartWidth() {
    var main = document.getElementById('main'), cw = main && main.clientWidth;
    var w = cw ? cw - 60 : 720;   // 减掉页面和卡片的左右留白
    return Math.max(280, Math.min(1280, w));
  }
  // 窄图矮一点(不然手机上一张图占半屏), 宽屏封顶原高度不纵向拉长
  function chartHeight(H, W) { return Math.round(H * Math.max(0.72, Math.min(1, W / 720))); }
  // 先按估的宽度画; 放进页面后量一下实际宽度(两栏并排时只有一半宽), 差得多就按实际宽度重画一次
  function responsive(build) {
    var W = chartWidth();
    var box = h('div.chartbox', build(W));
    if (typeof ResizeObserver === 'undefined') return box;
    var seen = false;
    var ro = new ResizeObserver(function () {
      if (!box.isConnected) { if (seen) ro.disconnect(); return; }   // 页面换掉了
      seen = true;
      var w = box.clientWidth;
      if (!w) return;
      var want = Math.max(280, Math.min(1280, Math.round(w)));
      if (Math.abs(want - W) < Math.max(24, W * 0.08)) return;
      W = want;
      hideTip();
      box.innerHTML = '';
      box.appendChild(build(W));
    });
    ro.observe(box);
    if (PB.onCleanup) PB.onCleanup(function () { ro.disconnect(); });
    return box;
  }

  // 柱状图: items = [{label, value, tip:[...], onclick}], opts = {height, kind: 'pnl'|'vol', short: fn}
  function bars(items, opts) {
    opts = opts || {};
    return responsive(function (W) { return barsSvg(items, opts, W); });
  }
  function barsSvg(items, opts, W) {
    var H = chartHeight(opts.height || 220, W), padL = 56, padR = 10, padT = 12, padB = 26;
    var vals = items.map(function (d) { return d.value || 0; });
    var min = Math.min(0, Math.min.apply(null, vals.concat([0]))), max = Math.max(0, Math.max.apply(null, vals.concat([0])));
    if (min === 0 && max === 0) max = 1;
    var tk = ticks(min, max, 4);
    min = Math.min(min, tk[0]); max = Math.max(max, tk[tk.length - 1]);
    var y = function (v) { return padT + (max - v) * (H - padT - padB) / (max - min); };
    var n = Math.max(1, items.length), bw = (W - padL - padR) / n;
    var svg = s('svg', { viewBox: '0 0 ' + W + ' ' + H, class: 'chart', preserveAspectRatio: 'none' });
    tk.forEach(function (v) {
      svg.appendChild(s('line', { x1: padL, x2: W - padR, y1: y(v), y2: y(v), class: v === 0 ? 'axis' : 'grid' }));
      svg.appendChild(s('text', { x: padL - 6, y: y(v) + 4, class: 'tick', 'text-anchor': 'end' }, [tickFmt(v, tk)]));
    });
    // 窄图少标几个日期 / 钟点, 免得字挤在一起
    var every = Math.ceil(n / Math.max(4, Math.floor((opts.maxLabels || 12) * Math.min(1, W / 720))));
    var lastTapIdx = -1, lastTapAt = 0, lastTouch = false;
    items.forEach(function (d, i) {
      var v = d.value || 0, x = padL + i * bw + bw * 0.14, w = Math.max(1, bw * 0.72);
      var y0 = y(Math.max(0, v)), y1 = y(Math.min(0, v));
      var bh = Math.max(v === 0 ? 0 : 1, y1 - y0);
      var cls = opts.kind === 'vol' ? 'bar vol' : (v >= 0 ? 'bar gain' : 'bar loss');
      var rectAttrs = { x: x, y: y0, width: w, height: bh, class: cls + (d.onclick ? ' click' : '') + (d.dim ? ' dim' : '') + (d.active ? ' active' : '') };
      if (w >= 5 && bh >= 4) { rectAttrs.rx = 2.5; rectAttrs.ry = 2.5; }
      var r = s('rect', rectAttrs);
      var hit = s('rect', { x: padL + i * bw, y: padT, width: bw, height: H - padT - padB, class: 'hit' + (d.onclick ? ' click' : '') });
      var tip = d.tip || [d.label, fmt.signed(v)];
      [r, hit].forEach(function (el) {
        el.addEventListener('pointerdown', function (e) { lastTouch = e.pointerType === 'touch'; });
        // 触屏点一下, 浏览器会先补一个 mousemove、点完可能再补一个 mouseleave: 先看数再打开的图由 click 管, 都不理
        el.addEventListener('pointermove', function (e) { if (e.pointerType !== 'touch') lastTouch = false; });
        el.addEventListener('mousemove', function (e) { if (!lastTouch || !opts.touchTipFirst) showTip(e, tip); });
        el.addEventListener('mouseleave', function () { if (!lastTouch) hideTip(); });
        if (d.onclick || opts.touchTipFirst) {
          el.addEventListener('click', function (e) {
            if (opts.touchTipFirst && lastTouch) {
              var now = Date.now();
              if (!d.onclick || lastTapIdx !== i || !tipShown() || now - lastTapAt > 5000) {
                lastTapIdx = i;
                lastTapAt = now;
                showTip(e, tip, null, d.onclick);
                return;
              }
              lastTapIdx = -1;
            }
            if (d.onclick) { hideTip(); d.onclick(); }
          });
        }
      });
      svg.appendChild(r); svg.appendChild(hit);
      if (i % every === 0) svg.appendChild(s('text', { x: padL + i * bw + bw / 2, y: H - 8, class: 'tick', 'text-anchor': 'middle' }, [d.short || d.label]));
    });
    return svg;
  }

  // 折线: points = [{x(数字), y, label, tip, onclick}], opts = {height, area: true, xticks, xfmt, x0, x1, dots, touchTipFirst}
  function line(points, opts) {
    opts = opts || {};
    return responsive(function (W) { return lineSvg(points, opts, W); });
  }
  function lineSvg(points, opts, W) {
    var H = chartHeight(opts.height || 200, W), padL = 56, padR = 12, padT = 12, padB = 26;
    var svg = s('svg', { viewBox: '0 0 ' + W + ' ' + H, class: 'chart', preserveAspectRatio: 'none' });
    if (!points.length) return svg;
    var xs = points.map(function (p) { return p.x; }), ys = points.map(function (p) { return p.y; });
    var x0 = opts.x0 != null ? opts.x0 : Math.min.apply(null, xs);
    var x1 = opts.x1 != null ? opts.x1 : Math.max.apply(null, xs);
    if (x0 >= x1) x1 = x0 + 1;
    var min = opts.min != null ? opts.min : Math.min(0, Math.min.apply(null, ys)), max = opts.max != null ? opts.max : Math.max(0, Math.max.apply(null, ys));
    if (min === max) max = min + 1;
    var tk = opts.ticks || ticks(min, max, 4);
    if (opts.min == null) min = Math.min(min, tk[0]);
    if (opts.max == null) max = Math.max(max, tk[tk.length - 1]);
    var X = function (v) { return padL + (v - x0) * (W - padL - padR) / (x1 - x0); };
    var Y = function (v) { return padT + (max - v) * (H - padT - padB) / (max - min); };
    tk.forEach(function (v) {
      svg.appendChild(s('line', { x1: padL, x2: W - padR, y1: Y(v), y2: Y(v), class: v === 0 && opts.min == null ? 'axis' : 'grid' }));
      svg.appendChild(s('text', { x: padL - 6, y: Y(v) + 4, class: 'tick', 'text-anchor': 'end' }, [opts.yfmt ? opts.yfmt(v) : tickFmt(v, tk)]));
    });
    // X 轴刻度: 没显式传 xticks 但传了 xfmt 时自动生成 3~5 个刻度
    var xticks = opts.xticks;
    if (xticks == null && opts.xfmt && x1 > x0) {
      var nTicks = W < 420 ? 3 : 5;
      xticks = [];
      for (var ti = 0; ti < nTicks; ti++) {
        var xv = x0 + (x1 - x0) * ti / (nTicks - 1);
        xticks.push({ x: xv, label: opts.xfmt(xv) });
      }
    }
    var lastLabelX = -1e9;
    (xticks || []).forEach(function (t) {
      if (t.x < x0 - 1 || t.x > x1 + 1) return;
      var tx = X(t.x);
      if (t.mark) svg.appendChild(s('line', { x1: tx, x2: tx, y1: padT, y2: H - padB, class: 'mark' }));
      if (t.label && Math.abs(tx - lastLabelX) >= 56) {
        var anchor = tx <= padL + 24 ? 'start' : (tx >= W - padR - 24 ? 'end' : 'middle');
        svg.appendChild(s('text', { x: tx, y: H - 8, class: 'tick', 'text-anchor': anchor }, [t.label]));
        lastLabelX = tx;
      }
    });
    var d = points.map(function (p, i) { return (i ? 'L' : 'M') + X(p.x).toFixed(1) + ' ' + Y(p.y).toFixed(1); }).join(' ');
    var last = points[points.length - 1].y;
    var cls = opts.cls || (last >= 0 ? 'gain' : 'loss');
    if (opts.step) {
      d = points.map(function (p, i) {
        var px = X(p.x).toFixed(1), py = Y(p.y).toFixed(1);
        if (!i) return 'M' + px + ' ' + py;
        return 'H' + px + ' V' + py;
      }).join(' ');
    }
    if (opts.area && points.length > 1) {
      var gradId = 'poly-cg-' + (++gid);
      var baseY = Math.min(H - padB, Math.max(padT, Y(0)));
      var invert = max <= 0;
      svg.appendChild(s('defs', {}, [
        s('linearGradient', { id: gradId, x1: '0', y1: invert ? '1' : '0', x2: '0', y2: invert ? '0' : '1' }, [
          s('stop', { offset: '0%', class: 'area-stop-top ' + cls }),
          s('stop', { offset: '100%', class: 'area-stop-bot ' + cls })
        ])
      ]));
      var firstX = X(points[0].x).toFixed(1);
      var lastX = X(points[points.length - 1].x).toFixed(1);
      var areaD = d + ' L' + lastX + ' ' + baseY.toFixed(1) + ' L' + firstX + ' ' + baseY.toFixed(1) + ' Z';
      svg.appendChild(s('path', { d: areaD, fill: 'url(#' + gradId + ')', class: 'area ' + cls }));
    }
    svg.appendChild(s('path', { d: d, class: 'line ' + cls }));
    // 鼠标/触屏沿着线看数值: hit 垫在 dots 下面, 这样悬停散点优先看该笔成交, 空白处与移动端轻点都能就近吸附
    var hasClick = points.some(function (p) { return typeof p.onclick === 'function'; });
    var hit = s('rect', { x: padL, y: padT, width: W - padL - padR, height: H - padT - padB, class: 'hit' + (hasClick ? ' click' : '') });
    var guide = s('line', { y1: padT, y2: H - padB, class: 'guide', visibility: 'hidden' });
    var guideDot = s('circle', { r: 4, class: 'guidedot ' + cls, visibility: 'hidden' });
    function nearest(e) {
      var box = svg.getBoundingClientRect();
      if (!box.width) return points[0];
      var vx = x0 + ((e.clientX - box.left) * W / box.width - padL) * (x1 - x0) / (W - padL - padR);
      var best = points[0], bestDist = Math.abs(best.x - vx);
      for (var i = 1; i < points.length; i++) {
        var dist = Math.abs(points[i].x - vx);
        if (dist < bestDist) { best = points[i]; bestDist = dist; }
      }
      return best;
    }
    function focusPoint(e, best) {
      var bx = X(best.x), by = Y(best.y);
      guide.setAttribute('x1', bx); guide.setAttribute('x2', bx); guide.setAttribute('visibility', 'visible');
      guideDot.setAttribute('cx', bx); guideDot.setAttribute('cy', by); guideDot.setAttribute('visibility', 'visible');
      showTip(e, best.tip || [best.label || '', opts.yfmt ? opts.yfmt(best.y) : fmt.signed(best.y)], unfocus, lineTouch ? best.onclick : null);
    }
    function unfocus() {
      guide.setAttribute('visibility', 'hidden');
      guideDot.setAttribute('visibility', 'hidden');
    }
    var lineTouch = false, lastTapX = null, lastTapPx = 0, lastTapAt = 0;
    hit.addEventListener('pointerdown', function (e) { lineTouch = e.pointerType === 'touch'; });
    // 手机: 按住横着拖, 数跟着手指走; 竖着滑还是滚页面
    svg.style.touchAction = 'pan-y';
    hit.addEventListener('pointermove', function (e) { if (e.pointerType !== 'touch') lineTouch = false; else focusPoint(e, nearest(e)); });
    hit.addEventListener('mousemove', function (e) { if (!lineTouch) focusPoint(e, nearest(e)); });
    hit.addEventListener('click', function (e) {
      var best = nearest(e);
      if (lineTouch || !best.onclick) {
        var now = Date.now();
        // 点很密时同一个地方点两下也对不准同一个点: 离上次不远就算原处, 打开正显示着的那个
        // (数已经收起来的不算: 点到别处、滚动过, 再点是重新看数)
        if (!best.onclick || (opts.touchTipFirst && (lastTapX == null || !tipShown() || Math.abs(e.clientX - lastTapPx) > 20 || now - lastTapAt > 5000))) {
          lastTapX = best.x;
          lastTapPx = e.clientX;
          lastTapAt = now;
          focusPoint(e, best);
          return;
        }
        if (lineTouch && opts.touchTipFirst) best = points.filter(function (p) { return p.x === lastTapX; })[0] || best;
        lastTapX = null;
      }
      if (best.onclick) { hideTip(); best.onclick(); }
    });
    hit.addEventListener('mouseleave', function () { if (!lineTouch) hideTip(); });
    svg.appendChild(hit);
    (opts.dots || []).forEach(function (p) {
      var c = s('circle', { cx: X(p.x), cy: Y(p.y), r: p.r || 2.5, class: 'dot ' + (p.cls || '') });
      if (p.tip) {
        c.addEventListener('pointerdown', function (e) { lineTouch = e.pointerType === 'touch'; });
        c.addEventListener('mousemove', function (e) { showTip(e, p.tip); });
        c.addEventListener('click', function (e) { e.stopPropagation(); showTip(e, p.tip); });
        c.addEventListener('mouseleave', function () { if (!lineTouch) hideTip(); });
      }
      svg.appendChild(c);
    });
    svg.appendChild(guide);
    svg.appendChild(guideDot);
    return svg;
  }

  PB.charts = { bars: bars, line: line, hideTip: hideTip, tipShown: tipShown, responsive: responsive, height: chartHeight };
})();
