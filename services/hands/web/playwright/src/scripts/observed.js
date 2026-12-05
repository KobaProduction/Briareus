(() => {
    const glInfo = kind => {
        const gl = document.createElement('canvas').getContext(kind);
        if (!gl) return null;
        const ext = gl.getExtension('WEBGL_debug_renderer_info');
        return {vendor: ext ? gl.getParameter(ext.UNMASKED_VENDOR_WEBGL) : '',
                renderer: ext ? gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) : ''};
    };
    return {user_agent:navigator.userAgent,user_agent_brands:navigator.userAgentData?.brands??[],
        language:navigator.language,languages:navigator.languages,
        intl_locale:Intl.DateTimeFormat().resolvedOptions().locale,
        timezone:Intl.DateTimeFormat().resolvedOptions().timeZone,webdriver:navigator.webdriver,
        webgl:glInfo('webgl'),webgl2:glInfo('webgl2'),screen:{width:screen.width,height:screen.height}};
})()
