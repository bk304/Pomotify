## Configuração do Spotify

Crie um aplicativo no Spotify Developer Dashboard e cadastre um Redirect URI.
O valor precisa ser idêntico ao configurado em `RSPOTIFY_REDIRECT_URI`.

Exemplo de `.env` na raiz do projeto:

```dotenv
RSPOTIFY_CLIENT_ID=seu_client_id
RSPOTIFY_REDIRECT_URI=http://127.0.0.1:8888/callback
```

O exemplo usa PKCE (`AuthCodePkceSpotify`), portanto não exige armazenar um
client secret.

Na primeira execução, o rspotify abre o fluxo de autorização e lê o Redirect
URI retornado pela autenticação através da entrada padrão.

## Controles da TUI

- `p`: iniciar, pausar ou retomar o timer.
- `s`: pular para a próxima fase.
- `r`: reiniciar o timer.
- `d`: abrir o seletor de dispositivos; a seleção define o dispositivo padrão
  usado pelas operações de playback.
- `l`: escolher uma fase (Trabalho, Pausa Curta ou Pausa Longa) e associar uma
  playlist àquela fase.
- Nos seletores: `↑`/`↓` ou `k`/`j` navegam, `Enter` confirma, `Esc` volta e
  `r` atualiza os dados do Spotify.
- A primeira opção do seletor de playlists é `Nenhuma playlist`, que remove a
  associação daquela fase.
- A mesma playlist pode ser associada a quantas fases forem necessárias.
- `Esc`: fechar o popup de erro quando nenhum seletor estiver aberto.
- `q`  ou `Ctrl+C`: sair.
