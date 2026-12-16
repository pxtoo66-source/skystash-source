// Gives the Electron screens (src/ui) the same `window.api` they use there,
// talking to the Rust back end instead.
(() => {
  let dropSeq = 0;
  let lastDrop = 0;
  const handed = new Set();
  // Files dropped from the desktop: WebView2 hands their real paths to the
  // back end; the page gets a stand-in it passes along with upload:paths.
  window.addEventListener('drop', (e) => {
    const files = e.dataTransfer && e.dataTransfer.files;
    const wv = window.chrome && window.chrome.webview;
    if (files && files.length && wv && wv.postMessageWithAdditionalObjects) {
      lastDrop = ++dropSeq;
      wv.postMessageWithAdditionalObjects('skystash-drop:' + lastDrop, files);
    }
  }, true);
  const invoke = (cmd, args) => window.__TAURI_INTERNALS__.invoke(cmd, args);
  window.api = {
    native: 'rust', // lets the screens show what only this version can do
    call: (channel, ...args) => invoke('call', { channel, args }),
    on: (handler) => {
      window.__TAURI__.event.listen('event', (e) => handler(e.payload[0], e.payload[1]));
    },
    pathFor: () => {
      if (!lastDrop || handed.has(lastDrop)) return '';
      handed.add(lastDrop);
      return '\u0001drop:' + lastDrop;
    },
  };
})();
