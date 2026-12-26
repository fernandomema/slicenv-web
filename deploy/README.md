# Despliegue de slicenv-web en print.servitimo.net (`/slicer`)

Estado: solo el paquete y el codigo; **nada esta desplegado**. Nada de lo siguiente se ha ejecutado en vps3.

## Que hay
- `Dockerfile` (raiz): compila la app wasm (`build-web-app.sh`, perfil `web`) y el servidor nativo, copia Bambu Studio
  2.9.2.65 (misma AppImage fijada por SHA-256 que el Dockerfile del CRM) y arranca `slicenv-web-server` como usuario `app` (uid 10001).
  El plugin de red de Bambu **no** va en la imagen.
- `deploy/docker-compose.yml`: 1 instancia, 2 GB, 1,5 CPU, healthcheck (`/healthz`), `restart: unless-stopped`, volumen `slicenv-data`
  (`/data`: plugin + sesion de Bambu), etiquetas de Traefik (prefijo `/slicer`, prioridad 1000, forwardAuth al CRM, cabecera secreta).

## Seguridad
- Traefik pasa cada peticion por `forwardAuth` -> `/api/studio/auth` del CRM (cookie). Sin sesion del CRM no llega al contenedor.
- Ademas Traefik inyecta `X-Proxy-Secret`; el servidor (`--trust-forward-auth`) responde 403 a cualquier peticion sin ese secreto
  (comparacion en tiempo constante), asi que otro contenedor de la red no puede saltarse el CRM. Solo `/healthz` es libre.
- Una cuenta de Bambu por servidor (la sesion vive en `/data`, modo 0600). Sin CORS; CSP, `nosniff`, `X-Frame-Options`.

## Pasos manuales (requieren aprobacion del usuario)
1. **Construir la imagen** fuera de vps3 o en CI (tarda mucho y necesita disco): `docker build -t <registro>/slicenv-web:<tag> .`
2. **Secreto**: crear `SLICENV_PROXY_SECRET` (aleatorio, 32+ bytes) en el entorno del stack. *Aprobacion: secretos.*
3. **Crear contenedor + volumen** en vps3 con `deploy/docker-compose.yml` (`docker compose up -d`). *Aprobacion: crear contenedor y volumen.*
   Ajustar `image:` y, si el servicio swarm del CRM no es `web-xavv45`, la direccion del forwardAuth.
4. **Plugin de Bambu**: es software propietario de Bambu Lab (uso con tu propia cuenta, en tu servidor). Para instalarlo en `/data`
   descomenta `--allow-plugin-download` en `command:`, reinicia, y pulsa la instalacion (`POST /api/cloud/plugin/install`, ver
   docs/WEB-PORT.md); el servidor lo descarga de los servidores de Bambu. Quita el flag despues. *Aprobacion: descarga del plugin.*
5. **Cuenta de Bambu**: por el panel de cuenta de la app (codigo por correo) o con el token del CRM (siguiente seccion).
6. Comprobar: `https://print.servitimo.net/slicer/` con sesion del CRM abre la app; sin sesion redirige al login del CRM.

## Token del CRM (opcional)
El CRM guarda el token de Bambu. El servidor de Slicenv lo pide **servidor a servidor** por la red de Docker al endpoint interno del CRM
`GET /api/internal/bambu-token` (cabecera `Authorization: Bearer <CRM_INTERNAL_SECRET>`); el navegador nunca lo ve.
Activar: variable `CRM_INTERNAL_SECRET` (el mismo valor en el CRM y aqui) y `--crm-token-url=http://web-xavv45:3000/api/internal/bambu-token`.
Sin esa variable en el CRM el endpoint responde 404. *Aprobacion: variables de entorno en el CRM y en este stack.*

## Limites conocidos
- El envio por nube con el plugin oficial puede responder `-26` (firma) segun firmware; el usuario lo ha probado funcionando con su A1.
- `docker build` no se ha ejecutado aqui (disco local al 95 %): el Dockerfile esta revisado por lectura.

## Ajustes por usuario (`/api/state`)

El servidor guarda los ajustes del navegador (asistente, preferencias, presets) en `/data/state/<usuario>.bin`
(volumen `slicenv-data`, incluir en backups). El usuario viene de la cabecera `X-CRM-User`, que el proxy del CRM debe
enviar junto a `X-Proxy-Secret`; sin ella (o sin secreto) se usa `local`. Detalles en `docs/WEB-PORT.md`.

## Biblioteca del CRM (WebDAV)

Con `CRM_INTERNAL_SECRET` y `SLICENV_CRM_DAV_TOKEN_URL` (o `--crm-token-url`, de donde se deriva `.../dav-token`) el panel de biblioteca lista `Biblioteca/` y `Pedidos/` del CRM. El servidor hace de cliente WebDAV (renueva el token solo) y expone `GET /api/library/{status,tree,file?path=}` y `PUT /api/library/file?path=`; el navegador nunca ve el token. Guardar sube una version al origen (`Biblioteca/<modelo>/...`) o a `Biblioteca/_nuevo/` si el proyecto es nuevo; `Pedidos/` es solo lectura y `versiones/` no se lista ni se escribe.

## Gramos reales al CRM

Un proyecto abierto con `?open=/api/dl/<job>/<token>/<nombre>.3mf` recuerda ese origen; tras laminar, la web envia a `POST /api/crm/job-result` los gramos por filamento usado (`slice_info.config`, con torre y purga) y el servidor los reenvia a `<base de --crm-token-url>/job-result` con `CRM_INTERNAL_SECRET`. Valida job (uuid), token (hex) y gramos (0-20000, max 32). Si se guarda en otra ruta, el origen se pierde.
