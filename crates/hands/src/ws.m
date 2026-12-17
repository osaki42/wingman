// A small WebSocket on macOS's own networking. Callbacks run on one serial queue per socket.
#import <Foundation/Foundation.h>

typedef void (*wing_ws_cb)(void *ctx, int closed, const uint8_t *bytes, size_t len);

@interface WingSocket : NSObject
@property (strong) NSURLSessionWebSocketTask *task;
@property (strong) dispatch_queue_t queue;
@property wing_ws_cb cb;
@property void *ctx;
@end

@implementation WingSocket
- (void)give:(int)closed data:(NSData *)data {
    if (_cb) _cb(_ctx, closed, data.bytes, data.length);
}
- (void)lost:(NSError *)error {
    if (!_cb) return;
    NSString *said = _task.closeReason ? [[NSString alloc] initWithData:_task.closeReason encoding:NSUTF8StringEncoding] : nil;
    NSInteger http = [_task.response isKindOfClass:NSHTTPURLResponse.class] ? ((NSHTTPURLResponse *)_task.response).statusCode : 0;
    NSString *why = [NSString stringWithFormat:@"close %ld, http %ld: %@", (long)_task.closeCode, (long)http,
                     said.length ? said : (error.localizedDescription ?: @"connection ended")];
    [self give:1 data:[why dataUsingEncoding:NSUTF8StringEncoding]];
    _cb = NULL;
}
- (void)next {
    __weak WingSocket *weak = self;
    [_task receiveMessageWithCompletionHandler:^(NSURLSessionWebSocketMessage *m, NSError *error) {
        WingSocket *me = weak;
        if (!me) return;
        dispatch_async(me.queue, ^{
            if (!me.cb) return;
            if (error || !m) { [me lost:error]; return; }
            [me give:0 data:m.data ?: [m.string dataUsingEncoding:NSUTF8StringEncoding]];
            [me next];
        });
    }];
}
@end

void *wing_ws_open(const char *url, const char *key, wing_ws_cb cb, void *ctx) {
    @autoreleasepool {
        NSMutableURLRequest *r = [NSMutableURLRequest requestWithURL:[NSURL URLWithString:@(url)]];
        r.timeoutInterval = 15;
        [r setValue:@(key) forHTTPHeaderField:@"x-goog-api-key"];
        WingSocket *s = [WingSocket new];
        s.queue = dispatch_queue_create("wingman.socket", DISPATCH_QUEUE_SERIAL);
        s.cb = cb;
        s.ctx = ctx;
        s.task = [NSURLSession.sharedSession webSocketTaskWithRequest:r];
        s.task.maximumMessageSize = 16 << 20;
        [s.task resume];
        [s next];
        return (void *)CFBridgingRetain(s);
    }
}

void wing_ws_send(void *handle, const uint8_t *bytes, size_t len) {
    @autoreleasepool {
        WingSocket *s = (__bridge WingSocket *)handle;
        NSString *text = [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding];
        if (!text) return;
        __weak WingSocket *weak = s;
        [s.task sendMessage:[[NSURLSessionWebSocketMessage alloc] initWithString:text] completionHandler:^(NSError *error) {
            WingSocket *me = weak;
            if (error && me) dispatch_async(me.queue, ^{ [me lost:error]; });
        }];
    }
}

// After this returns no callback is running or will run, so the caller may free ctx.
void wing_ws_close(void *handle) {
    @autoreleasepool {
        WingSocket *s = CFBridgingRelease(handle);
        dispatch_sync(s.queue, ^{ s.cb = NULL; });
        [s.task cancelWithCloseCode:NSURLSessionWebSocketCloseCodeNormalClosure reason:nil];
    }
}
