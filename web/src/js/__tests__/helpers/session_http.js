import { appDom } from './app_dom.js';
import { listenHttp, replyJson } from './local_http.js';

const clientsPath = '/api/v1/terminal/clients';
const sessionsPath = '/api/v1/terminal/sessions';

export async function sessionHttp(clients = [], sessions = [], options) {
    const requests = [];
    const routes = new Map();
    const origin = await listenHttp((request, response) => {
        const chunks = [];
        request.on('data', chunk => chunks.push(chunk));
        request.on('end', () => {
            const [method, path] = [request.method, request.url];
            const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : undefined;
            requests.push({ method, path, body, response });
            const route = routes.get(`${method} ${path}`)?.shift();
            if (route) route(response, body);
            else if (path === clientsPath && method === 'GET') replyJson(response, clients);
            else if (path === sessionsPath && method === 'GET') replyJson(response, sessions);
            else if (path === '/api/v1/devices') replyJson(response, { devices: [] });
            else if (path === '/auth/providers') replyJson(response, { providers: [] });
            else response.writeHead(404).end();
        });
    });
    return { ...appDom(origin, options), requests, routes };
}
