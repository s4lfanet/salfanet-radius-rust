| NEXTAUTH_URL | listener Nginx | backend | cookie | HTTP | hulu (addr status) | badan (sha256 12) |
|---|---|---|---|---|---|---|
| https | https | node | __Secure-next-auth.session-token   | 200 | 127.0.0.1:3131 200     | c00d890775a9 |
| https | https | node | next-auth.session-token            | 401 | 127.0.0.1:3131 401     | - |
| https | https | node | -                                  | 401 | 127.0.0.1:3131 401     | - |
| https | http  | node | __Secure-next-auth.session-token   | 200 | 127.0.0.1:3131 200     | c00d890775a9 |
| https | http  | node | next-auth.session-token            | 401 | 127.0.0.1:3131 401     | - |
| https | http  | node | -                                  | 401 | 127.0.0.1:3131 401     | - |
| https | https | rust | __Secure-next-auth.session-token   | 200 | 127.0.0.1:3132 200     | c00d890775a9 |
| https | https | rust | next-auth.session-token            | 401 | 127.0.0.1:3132 401     | - |
| https | https | rust | -                                  | 401 | 127.0.0.1:3132 401     | - |
| https | http  | rust | __Secure-next-auth.session-token   | 200 | 127.0.0.1:3132 200     | c00d890775a9 |
| https | http  | rust | next-auth.session-token            | 401 | 127.0.0.1:3132 401     | - |
| https | http  | rust | -                                  | 401 | 127.0.0.1:3132 401     | - |
| http  | https | node | __Secure-next-auth.session-token   | 401 | 127.0.0.1:3131 401     | - |
| http  | https | node | next-auth.session-token            | 200 | 127.0.0.1:3131 200     | c00d890775a9 |
| http  | https | node | -                                  | 401 | 127.0.0.1:3131 401     | - |
| http  | http  | node | __Secure-next-auth.session-token   | 401 | 127.0.0.1:3131 401     | - |
| http  | http  | node | next-auth.session-token            | 200 | 127.0.0.1:3131 200     | c00d890775a9 |
| http  | http  | node | -                                  | 401 | 127.0.0.1:3131 401     | - |
| http  | https | rust | __Secure-next-auth.session-token   | 401 | 127.0.0.1:3132 401     | - |
| http  | https | rust | next-auth.session-token            | 200 | 127.0.0.1:3132 200     | c00d890775a9 |
| http  | https | rust | -                                  | 401 | 127.0.0.1:3132 401     | - |
| http  | http  | rust | __Secure-next-auth.session-token   | 401 | 127.0.0.1:3132 401     | - |
| http  | http  | rust | next-auth.session-token            | 200 | 127.0.0.1:3132 200     | c00d890775a9 |
| http  | http  | rust | -                                  | 401 | 127.0.0.1:3132 401     | - |
