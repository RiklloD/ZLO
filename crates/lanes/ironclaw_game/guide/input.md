# Playing

`action=input events=[…]`, one after the other. Places are parts of the picture: 0,0 is the top left, 1,1 the bottom right.

| kind | fields |
|---|---|
| `tap` | `key` (`Space`, `w`, `left`, `Enter`, `Digit1`…), `ms` (80) |
| `hold` | `key`, `ms`; `also: true` starts the next one at the same time |
| `down`, `up` | `key`, or `x`, `y`, `button` |
| `click` | `x`, `y`, `button` (0 left, 2 right) |
| `move`, `wheel` | `x`, `y`, (`dx`, `dy`) |
| `drag` | `x`, `y`, `to_x`, `to_y`, `ms` |
| `text` | `text` |
| `pad` | `axes`, `buttons`, `ms` |
| `action` | `name`, `args`: one the game offers for tests |
| `wait` | `ms` |

Any of them takes `wait` (ms) for a rest after it. Run right while attacking: `[{"kind":"hold","key":"d","ms":600,"also":true},{"kind":"wait","ms":200},{"kind":"tap","key":"j"}]`.

To think between two moves, `pause` first: a held game goes on only while your input lasts. Then look (`entities`, `shot`), then the next move.
