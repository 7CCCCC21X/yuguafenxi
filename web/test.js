// 网页里数字、日期怎么写的小测试(不用浏览器): node web/test.js
'use strict';
var assert = require('assert'), fs = require('fs'), path = require('path'), vm = require('vm');

var window = {};
vm.runInNewContext(fs.readFileSync(path.join(__dirname, 'js/util.js'), 'utf8'), { window: window, console: console, setTimeout: setTimeout });
var PB = window.PB, fmt = PB.fmt, dates = PB.dates;

function same(name, got, want) { assert.strictEqual(got, want, name + ': 得到 ' + got + ', 应该是 ' + want); }

// 比例取整, 但不到 100% 的不写成 100%, 不是 0 的不写成 0%(和 src/report.rs 的 win_pct 一样)
[
  [299, 300, '99.6%'], [2999, 3000, '99.9%'], [99999, 100000, '99.9%'], [300, 300, '100%'], [99, 100, '99%'], [996, 1000, '99.6%'],
  [0, 300, '0%'], [1, 300, '0.3%'], [1, 3000, '<0.1%'], [1, 2, '50%'], [301, 200, '151%'],
  [-1, 300, '-0.3%'], [-299, 300, '-99.6%'], [-1, 1e9, '0%'],
  // 全中的: 份数、金额分开加起来再比, 差一点点尾数不算差
  [99.99999999999997, 100, '100%'],
  [1, 0, '–'], [null, 10, '–'], [NaN, 10, '–']
].forEach(function (x) { same(x[0] + ' / ' + x[1], fmt.pct(x[0], x[1]), x[2]); });

// 日期: 年份打到一半的、不存在的日子都不算
[
  ['2026-12-21', true], ['2028-02-29', true], ['2026-02-29', false], ['2026-02-31', false], ['2026-13-01', false],
  ['0002-12-21', false], ['2019-12-31', false], ['2020-01-01', true], ['2026-1-1', false], ['', false], [undefined, false]
].forEach(function (x) { same('日期 ' + x[0], dates.valid(x[0]), x[1]); });
same('跨年', dates.add('2026-12-31', 1), '2027-01-01');
same('闰年', dates.add('2028-03-01', -1), '2028-02-29');

console.log('网页的数字、日期: 都对');
