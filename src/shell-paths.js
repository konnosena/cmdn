// Single place that turns dropped file paths into text typed into a shell.
export function formatDroppedPaths(paths, shell = 'cmd') {
  let quoted;
  if (shell === 'powershell') {
    quoted = paths.map(path => (/^[A-Za-z0-9_\\:.\-\/]+$/.test(path) ? path : `'${path.replace(/'/g, "''")}'`));
  } else if (shell === 'wsl') {
    quoted = paths.map(path => {
      const wslPath = toWslPath(path);
      return /^[A-Za-z0-9_\/.\-]+$/.test(wslPath) ? wslPath : `'${wslPath.replace(/'/g, "'\\''")}'`;
    });
  } else {
    quoted = paths.map(path => (/[\s&()^%!;,=`'+@$~\[\]{}]/.test(path) ? `"${path}"` : path));
  }
  return `${quoted.join(' ')} `;
}

export function toWslPath(path) {
  const drive = /^([A-Za-z]):(?:[\\/]|$)/.exec(path);
  if (drive) return `/mnt/${drive[1].toLowerCase()}/${path.slice(drive[0].length).replace(/\\/g, '/')}`;
  const wsl = /^\\\\wsl(?:\$|\.localhost)\\[^\\]+(?:\\|$)/i.exec(path);
  if (wsl) return `/${path.slice(wsl[0].length).replace(/\\/g, '/')}`;
  return path.replace(/\\/g, '/');
}
