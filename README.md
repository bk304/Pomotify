# Pomotify

Pomotify is a Spotify-integrated Pomodoro timer that helps you manage focused work sessions and breaks while automatically controlling music playback based on the current phase.

## Spotify Configuration

Create an application in the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard) and register a Redirect URI.

The default Redirect URI is `http://127.0.0.1:8888/callback`. If you want to use a different value, configure it in a `.env` file at the project root:

```dotenv
RSPOTIFY_CLIENT_ID=your_client_id
RSPOTIFY_REDIRECT_URI=http://127.0.0.1:8888/callback
```

Values defined in `.env` take priority over the defaults built into the application, so you only need to specify the variables you want to override.

Pomotify uses the PKCE authorization flow (`AuthCodePkceSpotify`), so no client secret is required.

On first launch, the application opens the Spotify authorization flow. Follow the instructions in the terminal to complete authentication.

## TUI Controls

- `p`: start, pause, or resume the timer.
- `s`: skip to the next phase.
- `r`: restart the timer.
- `d`: open the device selector. The selected device becomes the default for playback operations.
- `l`: choose a phase (Work, Short Break, or Long Break) and assign a playlist to it.
- In selectors:
  - `↑` / `↓` or `k` / `j`: navigate.
  - `Enter`: confirm.
  - `Esc`: go back.
  - `r`: refresh Spotify data.
- The first option in the playlist selector is `No playlist`, which removes the playlist assigned to that phase.
- The same playlist can be assigned to multiple phases.
- `Esc`: close an error popup when no selector is open.
- `q` or `Ctrl+C`: quit.
