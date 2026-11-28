
const LZString = require('C:/Users/15640/AppData/Roaming/moekoemusic/extensions/MoeKoe-EQ-Plugin-d3e67d3ea8cc1add48d6081f86d913f2402ab3fb/shared/lzstring.js');
const a = '{"v":"2.0","gains":[-6,-5.5,-5,-4.5,-4,-3.5,-3,-2.5,-2,-1.5,-1,-0.5,0,0.5,1,1.5,2,2.5,3,3.5,4,4.5,5,5.5,6,6,5,4,3,2,1]}';
const b = JSON.stringify({v:'2.0',preset:'低音增强',gains:[1,2,3,4,5,6,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]});
for (const s of [a,b]) {
  const c = LZString.compressToBase64(s);
  console.log(JSON.stringify({input:s, code:c, back:LZString.decompressFromBase64(c) === s}));
}
console.log(JSON.stringify({empty: LZString.compressToBase64(''), backEmpty: LZString.decompressFromBase64('')}));
