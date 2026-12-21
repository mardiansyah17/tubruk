// Now Playing helper for macOS, run by `osascript` (see `media.rs`). Reads one request per line from
// stdin and answers each with one line of JSON; exits when stdin closes (the editor quit).
ObjC.import('Foundation');

const framework = $.NSBundle.bundleWithPath('/System/Library/PrivateFrameworks/MediaRemote.framework/');
framework.load;
const cls = (name) => $.NSClassFromString(name);
ObjC.bindFunction('MRMediaRemoteSendCommand', ['bool', ['int', 'id']]);
ObjC.bindFunction('MRMediaRemoteSetElapsedTime', ['void', ['double']]);

function now() {
    const request = cls('MRNowPlayingRequest');
    const item = request.localNowPlayingItem;
    if (item.isNil()) return null;
    const info = item.nowPlayingInfo;
    const raw = (key) => info.valueForKey('kMRMediaRemoteNowPlayingInfo' + key);
    const get = (key, fallback) => {
        const value = raw(key);
        return value.isNil() ? fallback : ObjC.unwrap(value);
    };
    const title = get('Title', '');
    if (!title) return null;
    const enabled = [];
    const commands = request.localSupportedCommands;
    for (let i = 0; !commands.isNil() && i < commands.count; i++) {
        const c = commands.objectAtIndex(i);
        if (c.isEnabled) enabled.push(Number(c.command));
    }
    const stamp = raw('Timestamp');
    return {
        app: ObjC.unwrap(request.localNowPlayingPlayerPath.client.bundleIdentifier) || '',
        title,
        artist: get('Artist', ''),
        album: get('Album', ''),
        playing: !!request.localIsPlaying,
        position: Number(get('ElapsedTime', 0)),
        duration: Number(get('Duration', 0)),
        updated: stamp.isNil() ? null : stamp.timeIntervalSince1970,
        commands: enabled,
    };
}

function art() {
    const query = cls('MRPlaybackQueueRequest').defaultPlaybackQueueRequest;
    query.setArtworkWidth(600);
    query.setArtworkHeight(600);
    const config = cls('MRNowPlayingControllerConfiguration').alloc.initWithDestination(cls('MRDestination').localDestination);
    config.setRequestPlaybackQueue(true);
    config.setPlaybackQueueRequest(query);
    const controller = cls('MRNowPlayingController').alloc.initWithConfiguration(config);
    controller.beginLoadingUpdates;
    let image = null;
    for (let i = 0; i < 30 && !image; i++) {
        $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.05));
        const queue = controller.response.isNil() ? $() : controller.response.playbackQueue;
        if (queue.isNil() || queue.contentItems.count === 0) continue;
        const artwork = queue.contentItems.objectAtIndex(0).artwork;
        if (!artwork.isNil() && !artwork.imageData.isNil()) image = ObjC.unwrap(artwork.imageData.base64EncodedStringWithOptions(0));
    }
    controller.endLoadingUpdates;
    return image;
}

function answer(line) {
    const [name, value] = line.split(' ');
    switch (name) {
        case 'now': return now();
        case 'art': return art();
        case 'command': return !!$.MRMediaRemoteSendCommand(Number(value), $());
        case 'seek': $.MRMediaRemoteSetElapsedTime(Number(value)); return true;
    }
    return null;
}

const stdin = $.NSFileHandle.fileHandleWithStandardInput;
const stdout = $.NSFileHandle.fileHandleWithStandardOutput;
let pending = '';
for (;;) {
    const data = stdin.availableData;
    if (data.length === 0 || Number(data.length) === 0) break;
    pending += ObjC.unwrap($.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding));
    const lines = pending.split('\n');
    pending = lines.pop();
    for (const line of lines) {
        let reply = null;
        try { reply = answer(line); } catch (e) { /* the session ended meanwhile, or this macOS changed the framework */ }
        stdout.writeData($(JSON.stringify(reply) + '\n').dataUsingEncoding($.NSUTF8StringEncoding));
    }
}
