import {createRequire} from 'node:module';
import {existsSync,readdirSync,readFileSync,writeFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
const require=createRequire(new URL('../../../package.json',import.meta.url));
const resolveDir=fileURLToPath(new URL('../../hub/lib/',import.meta.url));
const output=fileURLToPath(new URL('../ui/external-media-contract.mjs',import.meta.url));
// The output must not depend on where this checkout's node_modules points (a worktree may link another
// checkout's). Comments are relative to src-tauri (where build.rs runs), and @jkamma/* workspace
// packages resolve to this checkout's packages/ directory, never through a node_modules link.
const workingDir=fileURLToPath(new URL('../src-tauri/',import.meta.url));
const packagesDir=new URL('../../../packages/',import.meta.url);
// esbuild's alias maps a package name to a path (plugins are not allowed in buildSync).
const alias={};
for(const name of readdirSync(packagesDir)){
  const dir=new URL(name+'/',packagesDir),manifest=new URL('package.json',dir);
  if(!existsSync(manifest))continue;
  const pkg=JSON.parse(readFileSync(manifest,'utf8')),entry=pkg.exports?.['.'];
  if(typeof pkg.name==='string'&&pkg.name.startsWith('@jkamma/')&&typeof entry==='string')alias[pkg.name]=fileURLToPath(new URL(entry,dir));
}
const contents=`export {normalizeVideoSource,parseExternalVideoInput} from './video-source.ts';
export {VIDEO_PURPOSES,parseVideoContextInput} from './video-context.ts';
export {normalizeMusicSource,parseMusicWorkInput} from './music-source.ts';`;
const result=require('esbuild').buildSync({stdin:{contents,resolveDir,loader:'ts'},bundle:true,absWorkingDir:workingDir,alias,format:'esm',platform:'browser',target:'es2022',write:false});
const text=result.outputFiles[0].text;
let existing;
try{existing=readFileSync(output,'utf8');}catch(error){if(error.code!=='ENOENT')throw error;}
if(existing!==text)writeFileSync(output,text);
