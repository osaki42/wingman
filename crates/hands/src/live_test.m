// In-memory WebSocket peer. No credentials or real device input.
#define WING_LIVE_TEST 1
#import "observer.m"
#import "live.inc"
int main(int argc, char **argv) {
    @autoreleasepool {
        if (@available(macOS 12.3, *)) {
            if (argc > 1) {
                BOOL task = !strcmp(argv[1], "task");
                __block NSData *nextFrame;
                generation = 1;
                if (task) activeTask = 1;
                dispatch_async(liveQueue(), ^{
                    client = [WingLive new];
                    client.token = 1;
                    if (task) client.task = @"Live click Search then type Paris";
                    [client connect:@"synthetic"];
                    if (!task) [client audio:[NSMutableData dataWithLength:3200]];
                    CIImage *image = [[CIImage imageWithColor:CIColor.redColor]
                        imageByCroppingToRect:CGRectMake(0, 0, 16, 16)];
                    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
                    [client video:[[CIContext contextWithOptions:nil] JPEGRepresentationOfImage:image colorSpace:space options:@{}]];
                    if (task) {
                        CIImage *updated = [[CIImage imageWithColor:CIColor.blueColor]
                            imageByCroppingToRect:CGRectMake(0, 0, 16, 16)];
                        nextFrame = [[CIContext contextWithOptions:nil] JPEGRepresentationOfImage:updated colorSpace:space options:@{}];
                    }
                    CGColorSpaceRelease(space);
                    if (!task) [client finish];
                });
                char out[1024] = {0};
                if (task) {
                    for (int step = 0; step < 2; ++step) {
                        size_t n = 1;
                        for (int i = 0; i < 100 && n == 1; ++i) {
                            [NSThread sleepForTimeInterval:0.02];
                            n = wing_task_poll(1, out, sizeof out);
                        }
                        assert(n > 1 && wing_task_current(1));
                        NSDictionary *args = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:out length:n] options:0 error:nil];
                        assert([args[@"value"] isEqual:step ? @"Paris" : @"Search"]);
                        assert(wing_task_poll(1, out, sizeof out) == 1);
                        if (step == 0) dispatch_sync(liveQueue(), ^{ [client video:nextFrame]; });
                        wing_task_reply(1, true);
                    }
                    for (int i = 0; i < 100 && wing_task_current(1); ++i)
                        [NSThread sleepForTimeInterval:0.02];
                    assert(!wing_task_current(1));
                    return 0;
                }
                for (int i = 0; i < 100 && !wing_live_hint(out, sizeof out); ++i)
                    [NSThread sleepForTimeInterval:0.05];
                assert(strcmp(out, "Search") == 0);
                wing_live_cancel();
                publishHint(@"late", 1);
                assert(!wing_live_hint(out, sizeof out));
                return 0;
            }
            NSMutableArray *wire = [NSMutableArray new];
            WingLive *actions = [WingLive new];
            actions.send = ^(NSDictionary *msg) { [wire addObject:msg]; };
            actions.task = @"click Search then type Paris";
            [actions setup];
            assert(wire[0][@"setup"][@"tools"]);
            [actions receive:@{@"setupComplete":@{}}];
            assert(wire.count == 1);
            [actions video:[NSMutableData dataWithLength:32]];
            NSDictionary *call = @{@"toolCall":@{@"functionCalls":@[@{@"id":@"one",
                @"name":@"desktop_step", @"args":@{@"action":@"click", @"value":@"Search"}}]}};
            [actions receive:call];
            assert(actions.call != nil);
            [actions respond:YES];
            assert([wire.lastObject[@"toolResponse"][@"functionResponses"][0][@"id"] isEqual:@"one"]);
            [actions receive:call];
            assert(actions.closed && !actions.call);
            [wire removeAllObjects];
            WingLive *live = [WingLive new];
            live.send = ^(NSDictionary *message) { [wire addObject:message]; };
            [live setup];
            assert(wire.count == 1 && wire[0][@"setup"]);
            NSData *pcm = [NSMutableData dataWithLength:3200];
            [live audio:pcm];
            assert(wire.count == 1);
            [live receive:@{@"setupComplete":@{}}];
            assert(wire[1][@"realtimeInput"][@"activityStart"]);
            assert(wire[2][@"realtimeInput"][@"audio"][@"data"]);
            [live video:pcm];
            assert(wire[3][@"realtimeInput"][@"video"][@"data"]);
            [live finish];
            assert(wire[4][@"realtimeInput"][@"activityEnd"]);
            [live audio:pcm];
            [live video:pcm];
            assert(wire.count == 5);
            [live receive:@{@"serverContent":@{@"outputTranscription":@{@"text":@"Search field"}}}];
            assert([live.hint isEqual:@"Search field"]);
            [live cancel];
            [live receive:@{@"setupComplete":@{}}];
            assert(wire.count == 5 && !live.hint);
            WingLive *slow = [WingLive new];
            slow.send = ^(NSDictionary *message) { [wire addObject:message]; };
            [slow setup];
            for (int i = 0; i < 100; ++i) [slow audio:pcm];
            assert(slow.closed && !slow.pending.length);
            [wire removeAllObjects];
            WingLive *quick = [WingLive new];
            quick.send = ^(NSDictionary *message) { [wire addObject:message]; };
            [quick setup];
            [quick video:pcm];
            [quick video:[@"last" dataUsingEncoding:NSUTF8StringEncoding]];
            [quick audio:pcm];
            [quick finish];
            [quick receive:@{@"setupComplete":@{}}];
            assert(wire.count == 5 && wire[4][@"realtimeInput"][@"activityEnd"]);
            assert([wire[3][@"realtimeInput"][@"video"][@"data"] isEqual:@"bGFzdA=="]);
        }
    }
}
