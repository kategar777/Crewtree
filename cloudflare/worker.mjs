export default {
    fetch(request) {
        if (!['GET', 'HEAD'].includes(request.method)) {
            return new Response('Method not allowed', { status: 405, headers: { Allow: 'GET, HEAD' } });
        }
        const asset = assets[new URL(request.url).pathname.replace(/^\/dibs(?=\/|$)/, '') || '/'];
        if (!asset) return new Response('Not found', { status: 404 });
        const headers = {
            'Content-Type': asset.type,
            'X-Content-Type-Options': 'nosniff',
            'Cache-Control': 'public, max-age=300',
        };
        if (asset.filename) headers['Content-Disposition'] = `attachment; filename="${asset.filename}"`;
        const body = request.method === 'HEAD' ? null :
            asset.base64 ? Uint8Array.fromBase64(asset.body) : asset.body;
        return new Response(body, { headers });
    },
};
