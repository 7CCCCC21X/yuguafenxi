// 图: 柱状图(每天、每小时的盈亏 / 成交额)、折线(累计盈亏)、单轮的成交价走势。都是手画的 SVG。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  var NS = 'http://www.w3.org/2000/svg';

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

  function tipBox() {
    var t = document.getElementById('charttip');
    if (!t) { t = h('div.charttip'); t.id = 'charttip'; document.body.appendChild(t); }
    return t;
  }
  function showTip(evt, lines) {
    var t = tipBox();
    t.innerHTML = '';
    lines.forEach(function (l, i) { t.appendChild(h(i === 0 ? 'b' : 'div', l)); });
    t.style.display = 'block';
    var x = evt.clientX + 14, y = evt.clientY + 14;
    var w = t.offsetWidth, hh = t.offsetHeight;
    if (x + w > window.innerWidth - 8) x = evt.clientX - w - 14;
    if (y + hh > window.innerHeight - 8) y = evt.clientY - hh - 14;
    t.style.left = x + 'px'; t.style.top = y + 'px';
  }
  function hideTip() { var t = document.getElementById('charttip'); if (t) t.style.display = 'none'; }

  // 图的宽度(SVG 坐标): 宽屏固定 720; 手机上跟着页面宽度走, 让 1 个单位差不多就是 1 像素,
  // 不然 720 宽的图缩到 330 像素, 11px 的刻度字只剩 5px 看不清
  function chartWidth() {
    var main = document.getElementById('main'), cw = main && main.clientWidth;
    var w = cw ? cw - 60 : 720;   // 减掉页面和卡片的左右留白
    return Math.max(280, Math.min(720, w));
  }
  // 窄图矮一点(不然手机上一张图占半屏), 但最多矮到 7 成
  function chartHeight(H, W) { return Math.round(H * Math.max(0.7, W / 720)); }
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
      var want = Math.max(280, Math.min(720, Math.round(w)));
      if (Math.abs(want - W) < W * 0.1) return;
      W = want;
      hideTip();
      box.innerHTML = '';
      box.appendChild(build(W));
    });
    ro.observe(box);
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
      svg.appendChild(s('text', { x: padL - 6, y: y(v) + 4, class: 'tick', 'text-anchor': 'end' }, [fmt.compact(v)]));
    });
    // 窄图少标几个日期 / 钟点, 免得字挤在一起
    var every = Math.ceil(n / Math.max(4, Math.floor((opts.maxLabels || 12) * Math.min(1, W / 720))));
    items.forEach(function (d, i) {
      var v = d.value || 0, x = padL + i * bw + bw * 0.14, w = Math.max(1, bw * 0.72);
      var y0 = y(Math.max(0, v)), y1 = y(Math.min(0, v));
      var cls = opts.kind === 'vol' ? 'bar vol' : (v >= 0 ? 'bar gain' : 'bar loss');
      var r = s('rect', { x: x, y: y0, width: w, height: Math.max(v === 0 ? 0 : 1, y1 - y0), class: cls + (d.onclick ? ' click' : '') + (d.dim ? ' dim' : '') });
      var hit = s('rect', { x: padL + i * bw, y: padT, width: bw, height: H - padT - padB, class: 'hit' });
      var tip = d.tip || [d.label, fmt.signed(v)];
      [r, hit].forEach(function (el) {
        el.addEventListener('mousemove', function (e) { showTip(e, tip); });
        el.addEventListener('mouseleave', hideTip);
        if (d.onclick) el.addEventListener('click', function () { hideTip(); d.onclick(); });
      });
      svg.appendChild(r); svg.appendChild(hit);
      if (i % every === 0) svg.appendChild(s('text', { x: padL + i * bw + bw / 2, y: H - 8, class: 'tick', 'text-anchor': 'middle' }, [d.short || d.label]));
    });
    return svg;
  }

  // 折线: points = [{x(数字), y, label}], opts = {height, area: true}
  function line(points, opts) {
    opts = opts || {};
    return responsive(function (W) { return lineSvg(points, opts, W); });
  }
  function lineSvg(points, opts, W) {
    var H = chartHeight(opts.height || 200, W), padL = 56, padR = 12, padT = 12, padB = 26;
    var svg = s('svg', { viewBox: '0 0 ' + W + ' ' + H, class: 'chart', preserveAspectRatio: 'none' });
    if (!points.length) return svg;
    var xs = points.map(function (p) { return p.x; }), ys = points.map(function (p) { return p.y; });
    var x0 = Math.min.apply(null, xs), x1 = Math.max.apply(null, xs);
    if (x0 === x1) x1 = x0 + 1;
    var min = opts.min != null ? opts.min : Math.min(0, Math.min.apply(null, ys)), max = opts.max != null ? opts.max : Math.max(0, Math.max.apply(null, ys));
    if (min === max) max = min + 1;
    var tk = opts.ticks || ticks(min, max, 4);
    if (opts.min == null) min = Math.min(min, tk[0]);
    if (opts.max == null) max = Math.max(max, tk[tk.length - 1]);
    var X = function (v) { return padL + (v - x0) * (W - padL - padR) / (x1 - x0); };
    var Y = function (v) { return padT + (max - v) * (H - padT - padB) / (max - min); };
    tk.forEach(function (v) {
      svg.appendChild(s('line', { x1: padL, x2: W - padR, y1: Y(v), y2: Y(v), class: v === 0 && opts.min == null ? 'axis' : 'grid' }));
      svg.appendChild(s('text', { x: padL - 6, y: Y(v) + 4, class: 'tick', 'text-anchor': 'end' }, [opts.yfmt ? opts.yfmt(v) : fmt.compact(v)]));
    });
    (opts.xticks || []).forEach(function (t) {
      svg.appendChild(s('text', { x: X(t.x), y: H - 8, class: 'tick', 'text-anchor': 'middle' }, [t.label]));
      if (t.mark) svg.appendChild(s('line', { x1: X(t.x), x2: X(t.x), y1: padT, y2: H - padB, class: 'mark' }));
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
    svg.appendChild(s('path', { d: d, class: 'line ' + cls }));
    (opts.dots || []).forEach(function (p) {
      var c = s('circle', { cx: X(p.x), cy: Y(p.y), r: p.r || 2.5, class: 'dot ' + (p.cls || '') });
      if (p.tip) {
        c.addEventListener('mousemove', function (e) { showTip(e, p.tip); });
        c.addEventListener('mouseleave', hideTip);
      }
      svg.appendChild(c);
    });
    // 鼠标沿着线看数值
    var hit = s('rect', { x: padL, y: padT, width: W - padL - padR, height: H - padT - padB, class: 'hit' });
    var guide = s('line', { y1: padT, y2: H - padB, class: 'guide', visibility: 'hidden' });
    hit.addEventListener('mousemove', function (e) {
      var box = svg.getBoundingClientRect();
      var vx = x0 + ((e.clientX - box.left) * W / box.width - padL) * (x1 - x0) / (W - padL - padR);
      var best = points[0];
      points.forEach(function (p) { if (Math.abs(p.x - vx) < Math.abs(best.x - vx)) best = p; });
      guide.setAttribute('x1', X(best.x)); guide.setAttribute('x2', X(best.x)); guide.setAttribute('visibility', 'visible');
      showTip(e, best.tip || [best.label || '', fmt.signed(best.y)]);
    });
    hit.addEventListener('mouseleave', function () { guide.setAttribute('visibility', 'hidden'); hideTip(); });
    svg.appendChild(guide);
    if (!opts.dots || !opts.dots.length) svg.appendChild(hit);
    return svg;
  }

  PB.charts = { bars: bars, line: line, hideTip: hideTip };
})();
