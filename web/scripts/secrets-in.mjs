const patterns = [
  /SigningKey/,
  /client_secret/i,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
  /AKIA[0-9A-Z]{16}/,
  /password\s*=\s*['"][^'"]+['"]/i,
];

/** The patterns that match `text`. */
export const secretsIn = (text) => patterns.filter((p) => p.test(text));
