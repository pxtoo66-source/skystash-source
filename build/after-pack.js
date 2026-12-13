// Stamps the app icon and name into SkyStash.exe, so shortcuts and the
// taskbar show the logo. (electron-builder's own step for this is switched
// off because it needs a code-signing toolkit download.)
const path = require('path');
const rcedit = require('rcedit');

exports.default = async function afterPack(context) {
  if (context.electronPlatformName !== 'win32') return;
  const exe = path.join(context.appOutDir, `${context.packager.appInfo.productFilename}.exe`);
  await rcedit(exe, {
    icon: path.join(__dirname, 'icon.ico'),
    'version-string': { ProductName: 'SkyStash', FileDescription: 'SkyStash' },
  });
};
