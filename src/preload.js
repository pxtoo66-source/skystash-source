const { contextBridge, ipcRenderer, webUtils } = require('electron');

const CHANNELS = [
  'state',
  'vault:create', 'vault:unlock', 'vault:change', 'vault:lock', 'vault:reset',
  'keys:set', 'keys:replace',
  'login:start', 'login:provide', 'login:cancel', 'logout',
  'drive:refresh', 'drive:mkdir', 'drive:moveFolder', 'drive:deleteFolder',
  'drive:deleteFiles', 'drive:updateFile', 'drive:thumb',
  'upload:pick', 'upload:paths', 'transfer:cancel',
  'download:files', 'download:folder',
  'window:mode',
  'enc:set', 'enc:on',
];

contextBridge.exposeInMainWorld('api', {
  call: (channel, ...args) => {
    if (!CHANNELS.includes(channel)) throw new Error('Unknown channel ' + channel);
    return ipcRenderer.invoke(channel, ...args);
  },
  on: (handler) => {
    ipcRenderer.on('event', (_e, channel, payload) => handler(channel, payload));
  },
  pathFor: (file) => webUtils.getPathForFile(file),
});
