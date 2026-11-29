// Path text, without touching the file system. Works for both separators: the app shows
// Windows and POSIX paths.

/** Last component of a path ("/a/b/c.txt" → "c.txt"; a trailing separator is ignored). */
export const baseName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** Everything before the last component ("/a/b/c.txt" → "/a/b"). */
export const parentDir = (path: string) => path.replace(/[\\/][^\\/]*[\\/]?$/, "");
