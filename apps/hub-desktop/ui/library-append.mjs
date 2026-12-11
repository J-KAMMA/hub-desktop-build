// 一覧の末尾が見えたら次を足す（IntersectionObserver）。ボタンはキーボード用の代わりで、観測できるときは見えない。
// 行は作り直さず足すだけ。呼び出し側は、足し終えるたびに rearm() を呼ぶ（末尾がまだ見えているなら続けて読む）。
export function autoLoad(node, run, { rootMargin = '600px' } = {}) {
  const Observer = node?.ownerDocument?.defaultView?.IntersectionObserver;
  if (typeof Observer !== 'function') return { auto: false, rearm() {}, stop() {} };
  let io = new Observer(entries => {
    if (!node.isConnected) { io?.disconnect(); return; }
    if (entries.some(entry => entry.isIntersecting)) run();
  }, { rootMargin });
  io.observe(node);
  return {
    auto: true,
    rearm() { if (!io) return; io.unobserve(node); io.observe(node); },
    stop() { io?.disconnect(); io = null; },
  };
}

// 末尾の目印。中のボタンは観測できるときだけ視覚的に隠す（Tab で来たら出る）。
export function endMarker(document, button, run) {
  const end = document.createElement('div');
  end.className = 'library-end';
  end.append(button);
  const watcher = autoLoad(end, run);
  if (watcher.auto) button.classList.add('library-end__btn');
  return { end, watcher };
}
