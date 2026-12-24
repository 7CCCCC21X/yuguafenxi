// 手动选过浅色 / 深色的: 页面画出来之前就换上, 不然每次打开都先闪一下另一种颜色。看板和登录页的 <head> 里都用
(function () {
  try {
    var t = JSON.parse(localStorage.getItem('poly.theme'));
    if (t === 'light' || t === 'dark') document.documentElement.setAttribute('data-theme', t);
  } catch (e) { /* 存不了、读不出: 跟随系统 */ }
})();
