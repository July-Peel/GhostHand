(function () {
  try {
    var saved = localStorage.getItem('ghosthand-theme') || 'auto'
    var isDark = saved === 'dark' || (saved !== 'light' && window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches)
    document.documentElement.setAttribute('data-darkmode', String(!!isDark))
    if (localStorage.getItem('maofan-sidebar') === 'collapsed') {
      document.documentElement.setAttribute('data-sidebar', 'collapsed')
    }
    var nav = localStorage.getItem('maofan-nav')
    if (nav === 'top') {
      document.documentElement.setAttribute('data-nav', 'top')
    }
  } catch (e) {}
})()
