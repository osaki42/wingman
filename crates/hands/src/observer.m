// All session state lives on the main queue. Rust reads only the focus revision.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <stdatomic.h>

bool wing_task_active(void);
void wing_live_cancel(void);
static _Atomic uint64_t focusRevision;
static uint64_t sequence;
static void focusChanged(AXObserverRef source, AXUIElementRef element,
                         CFStringRef name, void *context) {
    atomic_store(&focusRevision, ++sequence);
}

API_AVAILABLE(macos(12.3))
@interface WingDesktop : NSObject <SCStreamOutput, SCStreamDelegate>
@property AXObserverRef ax;
@property (strong) SCStream *stream;
@property (strong) id latest;
@property uint64_t frameRevision;
@property BOOL stopped;
@end

@implementation WingDesktop
- (void)detach {
    if (!_ax) return;
    CFRunLoopRemoveSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(_ax), kCFRunLoopCommonModes);
    CFRelease(_ax);
    _ax = NULL;
}
- (void)attach {
    [self detach];
    self.latest = nil;
    atomic_store(&focusRevision, ++sequence);
    pid_t pid = NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier;
    if (pid <= 0 || !AXIsProcessTrusted()) return;
    if (AXObserverCreate(pid, focusChanged, &_ax) != kAXErrorSuccess) return;
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    AXUIElementSetMessagingTimeout(app, 0.05);
    AXObserverAddNotification(_ax, app, kAXFocusedWindowChangedNotification, NULL);
    AXObserverAddNotification(_ax, app, kAXFocusedUIElementChangedNotification, NULL);
    CFRelease(app);
    CFRunLoopAddSource(CFRunLoopGetMain(), AXObserverGetRunLoopSource(_ax), kCFRunLoopCommonModes);
}
- (void)activated:(NSNotification *)note {
    if (_stopped) return;
    if (wing_task_active()) wing_live_cancel();
    [self attach];
}
- (void)start {
    [NSWorkspace.sharedWorkspace.notificationCenter addObserver:self selector:@selector(activated:)
        name:NSWorkspaceDidActivateApplicationNotification object:nil];
    [self attach];
    if (!CGPreflightScreenCaptureAccess()) return;
    __weak WingDesktop *weak = self;
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *content, NSError *error) {
        dispatch_async(dispatch_get_main_queue(), ^{
            WingDesktop *owner = weak;
            if (!owner || owner.stopped || error) return;
            for (SCDisplay *display in content.displays) {
                if (display.displayID != CGMainDisplayID() || !display.width) continue;
                SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display excludingWindows:@[]];
                SCStreamConfiguration *config = [SCStreamConfiguration new];
                config.width = MIN(960, display.width);
                config.height = config.width * display.height / display.width;
                config.minimumFrameInterval = CMTimeMake(1, 15);
                config.queueDepth = 3;
                config.showsCursor = NO;
                SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:config delegate:owner];
                if (![stream addStreamOutput:owner type:SCStreamOutputTypeScreen
                    sampleHandlerQueue:dispatch_get_main_queue() error:nil]) return;
                owner.stream = stream;
                [stream startCaptureWithCompletionHandler:^(NSError *failure) {
                    dispatch_async(dispatch_get_main_queue(), ^{
                        WingDesktop *current = weak;
                        if (failure) current.stream = nil;
                        else if (!current || current.stopped) [stream stopCaptureWithCompletionHandler:nil];
                    });
                }];
                break;
            }
        });
    }];
}
- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sample ofType:(SCStreamOutputType)type {
    if (_stopped || stream != _stream || !CMSampleBufferIsValid(sample)) return;
    [self acceptSample:sample];
}
- (void)acceptSample:(CMSampleBufferRef)sample {
    NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSNumber *status = attachments.firstObject[SCStreamFrameInfoStatus];
    if (status && status.integerValue == SCFrameStatusIdle) return;
    if (!status || status.integerValue != SCFrameStatusComplete) {
        self.latest = nil;
        return;
    }
    self.latest = (__bridge id)CMSampleBufferGetImageBuffer(sample);
    self.frameRevision++;
}
- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (self.stream == stream) { self.latest = nil; self.stream = nil; }
    });
}
- (void)stop {
    _stopped = YES;
    [NSWorkspace.sharedWorkspace.notificationCenter removeObserver:self];
    [self detach];
    atomic_store(&focusRevision, 0);
    self.latest = nil;
    [_stream stopCaptureWithCompletionHandler:nil];
    self.stream = nil;
}
@end

// Local tool observation and opt-in cloud sharing have separate lifetimes.
static WingDesktop *session API_AVAILABLE(macos(12.3));
static void setObserver(unsigned consumer, bool enabled) API_AVAILABLE(macos(12.3)) {
    static unsigned users;
    users = enabled ? users | consumer : users & ~consumer;
    if (users && !session) {
        session = [WingDesktop new];
        [session start];
    } else if (!users && session) {
        [session stop];
        session = nil;
    }
}

void wing_observe(bool enabled) {
    if (@available(macOS 12.3, *)) {
        dispatch_async(dispatch_get_main_queue(), ^{ setObserver(1, enabled); });
    }
}

uint64_t wing_focus_revision(void) { return atomic_load(&focusRevision); }

#import "live.inc"

// Only our typing field should borrow keys from the foreground app.
static _Atomic uint32_t capsuleNumber;
static int capsuleThrough;  // main queue only

// While Wingman itself clicks, its capsule must not catch the click. Waits briefly so the change is in place first.
void wing_capsule_through(bool on) {
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    dispatch_async(dispatch_get_main_queue(), ^{
        capsuleThrough += on ? 1 : -1;
        [[NSApp windowWithWindowNumber:atomic_load(&capsuleNumber)] setIgnoresMouseEvents:capsuleThrough > 0];
        dispatch_semaphore_signal(done);
    });
    if (on) dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 200 * NSEC_PER_MSEC));
}

void wing_capsule_keys(uint32_t number, bool typing) {
    atomic_store(&capsuleNumber, number);
    dispatch_async(dispatch_get_main_queue(), ^{
        NSWindow *window = [NSApp windowWithWindowNumber:number];
        if (![window isKindOfClass:NSPanel.class]) return;
        NSPanel *panel = (NSPanel *)window;
        panel.becomesKeyOnlyIfNeeded = YES;
        if (typing) [panel makeKeyWindow];
        else if (panel.isKeyWindow) [panel resignKeyWindow];
    });
}
